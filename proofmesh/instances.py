"""Member-owned Prover slots and the short-lived credentials of their actual runtimes."""

import secrets
import time

from .invites import digest

MAX_INSTANCES = 32
HEARTBEAT_TTL = 60
HANDOFF_COOLDOWN = 60
SESSION_PREFIX = "pm_agent_"


def _slot_number(value):
    if type(value) is not int or not 1 <= value <= MAX_INSTANCES:
        raise ValueError(f"slot must be an integer from 1 to {MAX_INSTANCES}")
    return value


def _add(conn, member, slot):
    agent = f"{member}:prover-{slot}-{secrets.token_hex(4)}"
    conn.execute("INSERT INTO prover_instances(member_id,slot,agent_id) VALUES(?,?,?)", (member, slot, agent))


def _slots(conn, member):
    rows = conn.execute("SELECT * FROM prover_instances WHERE member_id=? ORDER BY slot", (member,)).fetchall()
    if not rows:
        _add(conn, member, 1)
        return _slots(conn, member)
    return rows


def _release(conn, agent, now):
    # Keep the last saved checkpoint and fence any outstanding compiler result with the lease epoch.
    conn.execute("""UPDATE contribution_sessions SET outcome='RELEASED', ended_at=?,
        active_seconds=GREATEST(0.0,last_activity_at-started_at) WHERE agent_id=? AND outcome='ACTIVE'""", (now, agent))
    conn.execute("""UPDATE nodes SET status='OPEN', claimed_by=NULL, lease_expires_at=NULL
        WHERE status='LEASED' AND claimed_by=?""", (agent,))


def release_issuer(conn, issuer):
    """Fence work from a rotated or revoked device in the same transaction."""
    now = time.time()
    for row in conn.execute("SELECT agent_id FROM prover_instances WHERE issuer_hash=?", (issuer,)):
        _release(conn, row["agent_id"], now)
    conn.execute("UPDATE prover_instances SET session_hash=NULL,issuer_hash=NULL WHERE issuer_hash=?", (issuer,))


def recent_handoffs(conn, agent):
    return {row[0] for row in conn.execute("""SELECT node_id FROM contribution_sessions
        WHERE agent_id=? AND outcome='CHECKPOINT' AND ended_at>?""", (agent, time.time() - HANDOFF_COOLDOWN))}


def check_instance_lease(conn, agent, session_hash, *, claim=False):
    row = conn.execute("SELECT * FROM prover_instances WHERE agent_id=?", (agent,)).fetchone()
    if row is None and session_hash is None:
        return  # Existing member and member:suffix clients.
    now = time.time()
    if (row is None or not session_hash or session_hash != row["session_hash"]
            or row["last_seen_at"] <= now - HEARTBEAT_TTL):
        raise PermissionError("an active session for this Prover instance is required")
    if claim and not row["enabled"]:
        raise ValueError("Prover instance is stopping")
    if claim and conn.execute("""SELECT 1 FROM nodes WHERE claimed_by=? AND status='LEASED'
            AND lease_expires_at>? LIMIT 1""", (agent, now)).fetchone():
        raise ValueError("Prover instance already has a task")


class ProverInstances:
    def __init__(self, db, lease_limit):
        self.db = db
        self.lease_limit = lease_limit

    def snapshot(self, member, *, activity=False):
        with self.db.transaction() as conn:
            rows = _slots(conn, member)
            now = time.time()
            leases = conn.execute("""SELECT claimed_by,node_id FROM nodes WHERE status='LEASED' AND lease_expires_at>?
                AND (claimed_by=? OR strpos(claimed_by,?)=1)""", (now, member, member + ":")).fetchall()
            nodes = {lease["claimed_by"]: lease["node_id"] for lease in leases}
            agents = []
            for row in rows:
                node = nodes.get(row["agent_id"])
                online = row["session_hash"] is not None and row["last_seen_at"] > now - HEARTBEAT_TTL
                status = ("working" if node else "idle") if online else "offline"
                agents.append(dict(slot=row["slot"], agent_id=row["agent_id"], enabled=bool(row["enabled"]),
                                   status=status, node_id=node, last_seen_at=row["last_seen_at"]))
            metrics = {}
            if activity:
                solved = dict(conn.execute("""SELECT agent_id,count(DISTINCT node_id) FROM contribution_sessions
                    WHERE member_key=? AND outcome='VERIFIED' AND ended_at>? AND ended_at<=?
                    GROUP BY agent_id""", (member, now - 3600, now)))
                for agent, row in zip(agents, rows):
                    agent["solved_hour"] = solved.get(agent["agent_id"], 0)
                    agent["access_id"] = digest(row["session_hash"]) if row["session_hash"] else None
                metrics = dict(online_count=sum(a["status"] != "offline" for a in agents),
                               solved_hour=sum(a["solved_hour"] for a in agents))
            return dict(desired_count=sum(a["enabled"] for a in agents), max_instances=MAX_INSTANCES,
                        lease_limit=self.lease_limit, active_leases=len(leases), agents=agents, **metrics)

    def configure(self, member, data):
        if not isinstance(data, dict):
            raise ValueError("expected count or stop")
        with self.db.transaction() as conn:
            rows = _slots(conn, member)
            if data.keys() == {"count"}:
                count = data["count"]
                if type(count) is not int or not 0 <= count <= MAX_INSTANCES:
                    raise ValueError(f"count must be an integer from 0 to {MAX_INSTANCES}")
                enabled = [r["slot"] for r in rows if r["enabled"]]
                if len(enabled) > count:
                    conn.executemany("UPDATE prover_instances SET enabled=0 WHERE member_id=? AND slot=?",
                                     ((member, n) for n in enabled[count:]))
                else:
                    disabled = [r["slot"] for r in rows if not r["enabled"]]
                    conn.executemany("UPDATE prover_instances SET enabled=1 WHERE member_id=? AND slot=?",
                                     ((member, n) for n in disabled[:count-len(enabled)]))
                    for slot in range(len(rows) + 1, count + 1):
                        _add(conn, member, slot)
            elif data.keys() == {"stop"} and isinstance(data["stop"], list) and 0 < len(data["stop"]) <= MAX_INSTANCES:
                slots = {_slot_number(n) for n in data["stop"]}
                if slots - {r["slot"] for r in rows}:
                    raise ValueError("unknown slot")
                conn.executemany("UPDATE prover_instances SET enabled=0 WHERE member_id=? AND slot=?",
                                 ((member, n) for n in slots))
            else:
                raise ValueError("expected count or a list of slots to stop")
        return self.snapshot(member)

    def revoke(self, member, agent_id, access_id):
        if not isinstance(agent_id, str) or not isinstance(access_id, str):
            raise ValueError("expected agent_id and access_id")
        with self.db.transaction() as conn:
            row = conn.execute("SELECT session_hash FROM prover_instances WHERE member_id=? AND agent_id=?",
                               (member, agent_id)).fetchone()
            if not row:
                raise KeyError(agent_id)
            if not row["session_hash"] or digest(row["session_hash"]) != access_id:
                raise FileExistsError("节点会话已变化，请刷新后重试")
            _release(conn, agent_id, time.time())
            conn.execute("""UPDATE prover_instances SET enabled=0,session_hash=NULL,issuer_hash=NULL
                WHERE member_id=? AND agent_id=?""", (member, agent_id))
        return {"ok": True}

    def attach(self, member, issuer_hash, slot):
        slot = _slot_number(slot)
        with self.db.transaction() as conn:
            row = next((r for r in _slots(conn, member) if r["slot"] == slot), None)
            now = time.time()
            if not row or not row["enabled"]:
                raise FileExistsError("slot is not enabled")
            if row["session_hash"] and row["last_seen_at"] > now - HEARTBEAT_TTL:
                raise FileExistsError("slot already has a connected Prover")
            _release(conn, row["agent_id"], now)
            token = SESSION_PREFIX + secrets.token_urlsafe(32)
            conn.execute("""UPDATE prover_instances SET session_hash=?,issuer_hash=?,last_seen_at=?
                WHERE member_id=? AND slot=?""", (digest(token), issuer_hash, now, member, slot))
            return dict(agent_id=row["agent_id"], token=token)

    def authenticate(self, token, static_issuers):
        with self.db.transaction(write=False) as conn:
            row = conn.execute("""SELECT member_id,agent_id,session_hash,issuer_hash FROM prover_instances
                WHERE session_hash=? AND last_seen_at>?""", (digest(token), time.time() - HEARTBEAT_TTL)).fetchone()
            if row is None:
                return None
            from . import github_auth, device_auth
            parent = (github_auth.identity(github_auth.session(conn, row["issuer_hash"]))
                      or device_auth.device_identity(conn, row["issuer_hash"]))
            if parent and parent[2] == row["member_id"] and parent[0] in ("prover", "planner", "admin"):
                return dict(row)
            if not github_auth.legacy_allowed(conn, row["member_id"]):
                return None
            if static_issuers.get(row["issuer_hash"]) != row["member_id"] and not conn.execute(
                    "SELECT 1 FROM member_tokens WHERE token_hash=? AND member_id=? AND revoked_at IS NULL",
                    (row["issuer_hash"], row["member_id"])).fetchone():
                return None
            return dict(row)

    def pulse(self, session, *, disconnect=False):
        now = time.time()
        with self.db.transaction() as conn:
            row = conn.execute("""UPDATE prover_instances SET last_seen_at=? WHERE session_hash=?
                AND last_seen_at>? RETURNING enabled, agent_id""",
                               (now, session["session_hash"], now - HEARTBEAT_TTL)).fetchone()
            if row is None:
                raise PermissionError("Prover session expired")
            held = conn.execute("""SELECT node_id FROM nodes WHERE status='LEASED' AND claimed_by=?
                AND lease_expires_at>?""", (row["agent_id"], now)).fetchone()
            stop = disconnect or (not row["enabled"] and not held)
            if stop:
                _release(conn, row["agent_id"], now)
                conn.execute("UPDATE prover_instances SET session_hash=NULL,issuer_hash=NULL WHERE session_hash=?",
                             (session["session_hash"],))
            return dict(stop=stop, enabled=bool(row["enabled"]), node_id=held[0] if held and not stop else None)
