"""GitHub App login and Host-owned team membership."""
import argparse
import base64
from dataclasses import dataclass, field
import hashlib
import hmac
import json
import os
import secrets
import time
from urllib.parse import urlencode, urlsplit
from urllib.request import Request, build_opener

from .instances import release_issuer
from .invites import digest, member_identifier, member_roles, VERIFIER_ROLES


@dataclass(frozen=True)
class App:
    client_id: str
    client_secret: str = field(repr=False)
    origin: str

    @classmethod
    def configured(cls, origin=None):
        client = os.getenv("PROOFMESH_GITHUB_CLIENT_ID")
        secret = os.getenv("PROOFMESH_GITHUB_CLIENT_SECRET")
        if client is None and secret is None:
            return None
        origin = (origin or os.getenv("PROOFMESH_ORIGIN", "")).rstrip("/")
        parsed = urlsplit(origin)
        if (not client or not secret or not parsed.hostname or parsed.username is not None or
                parsed.path or parsed.query or parsed.fragment or not (
                    parsed.scheme == "https" or parsed.scheme == "http" and
                    parsed.hostname in {"localhost", "127.0.0.1", "::1"})):
            raise ValueError("configure GitHub client ID, secret and canonical HTTPS PROOFMESH_ORIGIN")
        return cls(client, secret, origin)

    @property
    def callback(self):
        return self.origin + "/auth/github/callback"

    def begin(self, db):
        state, verifier = secrets.token_urlsafe(32), secrets.token_urlsafe(48)
        now = time.time()
        with db.transaction() as conn:
            conn.execute("DELETE FROM github_flows WHERE expires_at<=?", (now,))
            conn.execute("INSERT INTO github_flows VALUES(?,?,?)", (digest(state), verifier, now + 600))
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
        url = "https://github.com/login/oauth/authorize?" + urlencode(dict(client_id=self.client_id,
              redirect_uri=self.callback, state=state, code_challenge=challenge, code_challenge_method="S256"))
        return state, url

    def identify(self, code, verifier):
        payload = urlencode(dict(client_id=self.client_id, client_secret=self.client_secret, code=code,
                                 redirect_uri=self.callback, code_verifier=verifier)).encode()
        from .import_gap import NoRedirect
        opener = build_opener(NoRedirect())
        exchange = Request("https://github.com/login/oauth/access_token", data=payload,
                           headers={"Accept": "application/json"})
        with opener.open(exchange, timeout=10) as response:
            token = json.load(response)["access_token"]
        user = Request("https://api.github.com/user", headers={"Accept": "application/vnd.github+json",
                       "Authorization": "Bearer " + token, "User-Agent": "ProofMesh"})
        with opener.open(user, timeout=10) as response:
            profile = json.load(response)
        return profile["id"], profile["login"]

    def finish(self, db, state, cookie, code):
        if not state or not cookie or not hmac.compare_digest(state.encode(), cookie.encode()) or not code:
            raise PermissionError("GitHub login state mismatch")
        with db.transaction() as conn:
            flow = conn.execute("DELETE FROM github_flows WHERE state_hash=? AND expires_at>? RETURNING verifier",
                                (digest(state), time.time())).fetchone()
        if flow is None:
            raise PermissionError("GitHub login expired or already used")
        try:
            uid, login = self.identify(code, flow["verifier"])
            if type(uid) is not int or not 0 < uid < 2**63 or not isinstance(login, str) or not login:
                raise ValueError
        except (OSError, ValueError, KeyError, TypeError) as exc:
            raise ConnectionError("GitHub login unavailable") from exc
        bearer = "pm_web_" + secrets.token_urlsafe(32)
        with db.transaction() as conn:
            conn.execute("DELETE FROM github_sessions WHERE expires_at<=?", (time.time(),))
            conn.execute("INSERT INTO github_sessions VALUES(?,?,?,?)",
                         (digest(bearer), uid, login, time.time() + 8*3600))
            conn.execute("UPDATE github_members SET login=? WHERE github_id=?", (login, uid))
        return bearer


SESSION_COOKIE = "__Host-proofmesh_session"


def web_cookie(value, max_age):
    return f"{SESSION_COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}"


def session(conn, hashed):
    return conn.execute("""SELECT s.github_id,s.login,m.member_id,m.roles FROM github_sessions s
        LEFT JOIN github_members m USING(github_id) WHERE session_hash=? AND expires_at>?""",
        (hashed, time.time())).fetchone()


def identity(row):
    if row is not None and row["roles"] and row["roles"] != "[]":
        role, roles = member_roles({"roles": json.loads(row["roles"])})
        return role, roles, row["member_id"]


def audit(conn, actor, action, uid=None, member=None):
    conn.execute("INSERT INTO github_audit(actor,action,github_id,member_id,at) VALUES(?,?,?,?,?)",
                 (actor, action, uid, member, time.time()))


def legacy_identity(conn, credentials, hashed):
    for secret, ident in credentials.items():
        if hmac.compare_digest(hashed, digest(secret)):
            return ident
    row = conn.execute("SELECT member_id,roles FROM member_tokens WHERE token_hash=? AND revoked_at IS NULL",
                       (hashed,)).fetchone()
    if row:
        role, roles = member_roles({"roles": json.loads(row["roles"])})
        return role, roles, row["member_id"]


def bind(conn, actor, uid, login, member, roles):
    conn.execute("INSERT INTO github_members(github_id,login,member_id,roles,joined_at) VALUES(?,?,?,?,?)", (uid, login, member, json.dumps(sorted(roles)), time.time()))
    conn.execute("DELETE FROM github_requests WHERE github_id=? OR LOWER(member_id)=LOWER(?)", (uid, member))
    audit(conn, actor, "bind", uid, member)


def proposed_roles(ident):
    return sorted({"draft_verifier" if r in VERIFIER_ROLES else r for r in ident[1]})


def account(server, bearer, data):
    with server.service.db.transaction(write=bool(data)) as conn:
        row = session(conn, digest(bearer))
        if not row:
            raise PermissionError("GitHub session expired")
        uid, login, member, roles = row
        assigned_roles = json.loads(roles) if roles else []
        if roles == "[]":
            raise PermissionError("team membership was removed")
        if data:
            if set(data) == {"revoke_device"} and member and bearer.startswith("pm_web_"):
                if type(data["revoke_device"]) is not int:
                    raise ValueError("invalid device ID")
                device = conn.execute("DELETE FROM github_devices WHERE id=? AND github_id=? RETURNING token_hash",
                                      (data["revoke_device"], uid)).fetchone()
                if not device:
                    raise KeyError(data["revoke_device"])
                release_issuer(conn, device["token_hash"])
                audit(conn, member, "revoke_device", uid, member)
            elif member:
                raise ValueError("GitHub account already bound")
            elif set(data) == {"token"}:
                if not isinstance(data["token"], str) or not 1 <= len(data["token"]) <= 4096:
                    raise ValueError("invalid token")
                hashed = digest(data["token"])
                ident = legacy_identity(conn, server.credentials, hashed)
                deadline = legacy_deadline(conn)
                if deadline is not None and time.time() >= deadline:
                    raise PermissionError("legacy migration window closed")
                if not ident or not ident[2] or ident[0] == "admin":
                    raise PermissionError("an active named non-admin member token is required")
                if conn.execute("SELECT 1 FROM github_members WHERE LOWER(member_id)=LOWER(?)", (ident[2],)).fetchone():
                    raise ValueError("member already bound")
                conn.execute("""INSERT INTO github_requests(github_id,login,member_id,credential_hash,requested_at,request_id,roles)
                    VALUES(?,?,?,?,?,?,?) ON CONFLICT(github_id) DO UPDATE SET
                    login=excluded.login,member_id=excluded.member_id,credential_hash=excluded.credential_hash,
                    requested_at=excluded.requested_at,request_id=excluded.request_id,roles=excluded.roles""",
                             (uid, login, ident[2], hashed, time.time(), secrets.token_hex(16), json.dumps(proposed_roles(ident))))
                audit(conn, str(uid), "request", uid, ident[2])
            elif set(data) == {"code", "member_id", "roles"}:
                member, _, _, assigned_roles = server.service._consume_invite(conn, data["code"], data["member_id"],
                                                                     data["roles"], server.reserved_members)
                bind(conn, str(uid), uid, login, member, assigned_roles)
            else:
                raise ValueError("expected named token or invitation")
        pending = conn.execute("SELECT member_id FROM github_requests WHERE github_id=?", (uid,)).fetchone()
        work = {}
        for key, predicate in (
                ("solved", "status='VERIFIED' AND (contributor=:member OR strpos(contributor,:prefix)=1)"),
                ("active", "status='LEASED' AND lease_expires_at>:now AND (claimed_by=:member OR strpos(claimed_by,:prefix)=1)")):
            rows = conn.execute(f"""SELECT task_id,node_id,count(*) OVER() AS total FROM nodes
                WHERE {predicate} ORDER BY task_id,node_id LIMIT 20""",
                dict(member=member, prefix=member + ":", now=time.time())).fetchall() if member else []
            work[key] = dict(total=rows[0]["total"] if rows else 0,
                             nodes=[dict(task_id=r["task_id"], node_id=r["node_id"]) for r in rows])
        workers = []
        if member and bearer.startswith("pm_setup_"):
            cutoff = time.time() - getattr(server.service.verifier, "worker_stale_seconds", 90)
            workers = [dict(record) for record in conn.execute("""
                SELECT o.worker_id, COALESCE(w.jobs_completed,0) AS jobs_completed,
                       COALESCE(w.jobs_failed,0) AS jobs_failed, w.last_heartbeat_at,
                       CASE WHEN w.last_heartbeat_at >= ? THEN 1 ELSE 0 END AS online
                FROM verifier_worker_owners o LEFT JOIN verifier_workers w
                  ON w.worker_id=o.worker_id AND w.member_id=o.member_id
                WHERE o.member_id=? ORDER BY w.last_heartbeat_at DESC, o.worker_id
                """, (cutoff, member))]
        return dict(github_id=uid, login=login, member_id=member, roles=sorted(assigned_roles), verifier_history=workers,
                    pending=pending[0] if pending else None, work=work,
                    verifier_mode=getattr(server.service.verifier, "mode", "local"),
                    devices=[dict(d) for d in conn.execute("SELECT id,name,role FROM github_devices WHERE github_id=? ORDER BY id", (uid,))])


def legacy_deadline(conn):
    row = conn.execute("SELECT legacy_deadline FROM github_policy WHERE singleton=1").fetchone()
    return row[0] if row else None


def legacy_allowed(conn, member):
    deadline = legacy_deadline(conn)
    return (deadline is None or deadline > time.time()) and not conn.execute(
        "SELECT 1 FROM github_members WHERE LOWER(member_id)=LOWER(?) AND legacy_blocked=1", (member,)).fetchone()


def manage(server, actor, github_admin, data):
    with server.service.db.transaction(write=bool(data)) as conn:
        if data == {"action": "start_migration"}:
            if not github_admin:
                raise PermissionError("sign in with an approved GitHub admin first")
            conn.execute("UPDATE github_policy SET legacy_deadline=coalesce(legacy_deadline,?) WHERE singleton=1",
                         (time.time() + 30*86400,))
            audit(conn, actor, "start_migration")
        elif data:
            uid = data.get("github_id")
            if type(uid) is not int or not 0 < uid < 2**63:
                raise ValueError("invalid GitHub ID")
            action = data.get("action")
            if action in ("approve", "reject"):
                row = conn.execute("DELETE FROM github_requests WHERE github_id=? AND request_id=? RETURNING *", (uid, data.get("request_id"))).fetchone()
                if not row:
                    raise KeyError(uid)
                if action == "approve":
                    ident = legacy_identity(conn, server.credentials, row["credential_hash"])
                    deadline = legacy_deadline(conn)
                    if (not ident or ident[2] != row["member_id"] or ident[0] == "admin" or
                            deadline is not None and deadline <= time.time() or
                            proposed_roles(ident) != json.loads(row["roles"])):
                        raise PermissionError("legacy credential no longer eligible")
                    bind(conn, actor, uid, row["login"], ident[2], proposed_roles(ident))
                else:
                    audit(conn, actor, "reject", uid, row["member_id"])
            elif action in ("remove", "roles"):
                row = conn.execute("SELECT member_id FROM github_members WHERE github_id=?", (uid,)).fetchone()
                if not row:
                    raise KeyError(uid)
                if action == "remove":
                    conn.execute("UPDATE github_members SET roles='[]',legacy_blocked=1 WHERE github_id=?", (uid,))
                    conn.execute("DELETE FROM github_sessions WHERE github_id=?", (uid,))
                else:
                    _, roles = member_roles({"roles": data.get("roles")})
                    conn.execute("UPDATE github_members SET roles=?,legacy_blocked=1 WHERE github_id=?", (json.dumps(sorted(roles)), uid))
                for device in conn.execute("DELETE FROM github_devices WHERE github_id=? RETURNING token_hash", (uid,)).fetchall():
                    release_issuer(conn, device["token_hash"])
                conn.execute("UPDATE prover_instances SET session_hash=NULL,issuer_hash=NULL WHERE member_id=?", (row[0],))
                audit(conn, actor, action, uid, row[0])
            else:
                raise ValueError("unknown migration action")
        legacy = [dict(r, source="invite") for r in conn.execute(
            "SELECT member_id,token_hint,last_used_at,revoked_at FROM member_tokens ORDER BY member_id")]
        for secret, (_, _, member) in server.credentials.items():
            use = conn.execute("SELECT last_used_at FROM github_legacy_usage WHERE credential_hash=?",
                               (digest(secret),)).fetchone()
            legacy.append(dict(source="static", member_id=member, token_hint="static", revoked_at=None,
                               last_used_at=use[0] if use else None))
        return dict(deadline=legacy_deadline(conn), legacy=legacy, members=[dict(r) for r in conn.execute("SELECT * FROM github_members")],
                    requests=[dict(r) for r in conn.execute("SELECT github_id,login,member_id,roles,requested_at,request_id FROM github_requests")],
                    audit=[dict(r) for r in conn.execute("SELECT * FROM github_audit ORDER BY id DESC LIMIT 50")])


def main():
    from .db import ProofMeshDB
    parser = argparse.ArgumentParser(description="Bind the first or recovery administrator locally")
    parser.add_argument("--database-url", "--db", dest="db", default=None)
    parser.add_argument("--github-id", type=int, required=True)
    parser.add_argument("--member", required=True)
    parser.add_argument("--session-file", help="create a new private file with a 15-minute recovery credential")
    parser.add_argument("--confirm", action="store_true", required=True)
    args = parser.parse_args()
    if not 0 < args.github_id < 2**63:
        parser.error("invalid GitHub ID")
    db = ProofMeshDB(args.db)
    try:
        with db.transaction() as conn:
            member = member_identifier(args.member)
            conn.execute("INSERT INTO github_policy(singleton) VALUES(1) ON CONFLICT DO NOTHING")
            existing = conn.execute("SELECT member_id FROM github_members WHERE github_id=?", (args.github_id,)).fetchone()
            if existing is None:
                bind(conn, "local-operator", args.github_id, "", member, ["admin"])
            elif existing[0] != member:
                parser.error("GitHub ID is bound to another member")
            else:
                conn.execute("UPDATE github_members SET roles=? WHERE github_id=?", ('["admin"]', args.github_id))
            conn.execute("DELETE FROM github_sessions WHERE github_id=?", (args.github_id,))
            audit(conn, "local-operator", "recover_admin", args.github_id, member)
            if args.session_file:
                if os.name != "posix":
                    parser.error("the private recovery file requires POSIX file permissions")
                secret = "pm_recovery_" + secrets.token_urlsafe(32)
                conn.execute("INSERT INTO github_sessions VALUES(?,?,?,?)",
                             (digest(secret), args.github_id, "local-recovery", time.time()+900))
                with os.fdopen(os.open(args.session_file, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as f:
                    f.write(secret + "\n")
                audit(conn, "local-operator", "issue_recovery_session", args.github_id, member)
    finally:
        db.close()


if __name__ == "__main__":
    main()
