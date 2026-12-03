"""Opt-in research orders. Alternatives are not proof obligations."""

import json
import secrets
import time
from contextvars import ContextVar
from typing import NamedTuple

from .invites import clean_peer_text, digest, member_identifier, string
from .merger import obligation

HANDOFF_GRACE_SECONDS = 300
OPERATIONS = ("adopt", "guide", "route")

# Bound by the transport for one request, never taken from tool arguments.
research_session = ContextVar("research_session", default=None)
handoff_only = ContextVar("research_handoff_only", default=False)
parent_secret = ContextVar("research_parent_secret", default=None)


class Adoption(NamedTuple):
    work_id: int
    agent_id: str
    candidate_id: int
    epoch: int | None


def integer(value, name, maximum, minimum=1):
    if type(value) is not int or not minimum <= value <= maximum:
        raise ValueError(f"{name} must be an integer from {minimum} to {maximum}")
    return value


def participant(agent=None):
    from .service import _identity, check_agent_identity
    role, member, _ = _identity.get()
    if role not in ("prover", "planner", "admin") or not member:
        raise PermissionError("research requires a named participant")
    if agent is not None:
        check_agent_identity(string(agent, "agent_id"))
    return member


def check_credential(conn, member, *, work_id=None, epoch=None):
    """Recheck the authenticated bearer in the same transaction as a protected write."""
    credential = parent_secret.get()
    if research_session.get():
        if research_session.get() != (work_id, epoch):
            raise PermissionError("delegation belongs to another work item")
        grant = conn.execute("""SELECT parent_credential FROM exploration_grants
            WHERE credential=? AND work_id=? AND epoch=? AND operator=? AND handoff_until>?""",
            (credential, work_id, epoch, member, time.time())).fetchone()
        if not grant:
            raise PermissionError("research delegation expired or revoked")
        credential = grant["parent_credential"]
    if credential:
        # Static configuration is fixed for the host lifetime. Dynamic rows retain their revocation time.
        token = conn.execute("SELECT member_id,revoked_at FROM member_tokens WHERE token_hash=?",
                             (credential,)).fetchone()
        if token and (token["revoked_at"] is not None or token["member_id"] != member):
            raise PermissionError("research credential revoked")


def manager(conn, task_id, *, owner_only=False):
    from .service import assert_can_manage_task
    check_credential(conn, participant())
    assert_can_manage_task(conn, task_id, change_members=owner_only)


def text_field(value, name, limit=4096):
    return string(clean_peer_text(string(value, name, limit)).strip(), name, limit)


def work(conn, work_id):
    row = conn.execute("""SELECT w.*, s.enabled, n.version AS current_version, n.status AS node_status,
        t.status AS task_status FROM explorations w JOIN nodes n USING(node_id)
        JOIN tasks t ON t.task_id=w.task_id JOIN exploration_settings s ON s.task_id=w.task_id
        WHERE w.work_id=?""", (integer(work_id, "work_id", 2**63 - 1),)).fetchone()
    if not row:
        raise ValueError("unknown exploration")
    return row


def current_target(row):
    return (row["enabled"] and row["task_status"] == "ACTIVE" and row["version"] == row["current_version"]
            and row["node_status"] not in ("VERIFIED", "PRUNED"))


def current(row):
    if not current_target(row):
        raise ValueError("exploration disabled or target changed")


def holder(conn, row, agent_id, epoch):
    current(row)
    member = participant(agent_id)
    check_credential(conn, member, work_id=row["work_id"], epoch=epoch)
    integer(epoch, "epoch", 2**63 - 1)
    if (member != row["operator"] or agent_id != row["agent"] or epoch != row["epoch"]
            or row["status"] != "LEASED" or row["expires_at"] <= time.time()):
        raise PermissionError("active research lease required")


def event(conn, row, agent, kind, content="", *, target=None, source=None, decision=None, candidate=None, tokens_used=None):
    return conn.execute("""INSERT INTO exploration_events
        (work_id,operator,agent,epoch,kind,content,target_work,source_event,decision_id,candidate,tokens_used,created_at)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?)""", (row["work_id"], participant(agent), agent, row["epoch"],
        kind, content, target, source, decision, candidate, tokens_used, time.time())).lastrowid


def subtree_target(conn, row, node_id):
    lineage = conn.execute("""WITH RECURSIVE lineage(node_id,parent_node_id,version) AS (
        SELECT node_id,parent_node_id,version FROM nodes WHERE node_id=? AND task_id=? AND status!='PRUNED'
        UNION ALL SELECT n.node_id,n.parent_node_id,n.version FROM nodes n JOIN lineage l ON l.parent_node_id=n.node_id
        WHERE n.status!='PRUNED')
        SELECT node_id,version FROM lineage""", (node_id, row["task_id"]))
    versions = dict(lineage)
    if row["node_id"] not in versions:
        raise PermissionError("node outside the delegated subtree")
    return versions


def account_tokens(conn, row, epoch, tokens_used, lease_budget, lease_usage):
    if tokens_used is None:
        return
    integer(tokens_used, "tokens_used", 2**31 - 1, 0)
    if tokens_used + lease_usage > lease_budget or tokens_used + row["tokens_used"] > row["token_budget"]:
        raise ValueError("reported tokens exceed the remaining research budget")
    conn.execute("""UPDATE explorations SET tokens_used=tokens_used+?,
        lease_tokens_used=lease_tokens_used+CASE WHEN epoch=? THEN ? ELSE 0 END WHERE work_id=?""",
        (tokens_used, epoch, tokens_used, row["work_id"]))


def consume_compile(conn, row, agent_id, kind, source=None):
    changed = conn.execute("""UPDATE exploration_settings SET drafts_used=drafts_used+1
        WHERE task_id=? AND enabled=1 AND drafts_used<draft_limit""", (row["task_id"],)).rowcount
    if not changed:
        raise ValueError("research verification budget exhausted")
    event(conn, row, agent_id, kind, source=source)


def release_revoked_grants(conn, token_id):
    """Return only leases claimed with this dynamic credential, atomically with revocation."""
    leases = conn.execute("""SELECT w.work_id,w.epoch FROM explorations w
        JOIN exploration_grants g ON g.work_id=w.work_id AND g.epoch=w.epoch
        JOIN member_tokens m ON m.token_hash=g.parent_credential
        WHERE m.token_id=? AND m.revoked_at IS NOT NULL AND w.status='LEASED'""", (token_id,)).fetchall()
    for lease in leases:
        conn.execute("""INSERT INTO exploration_events(work_id,operator,agent,epoch,kind,content,created_at)
            VALUES(?,'host','host',?,'revoked','Parent membership credential revoked',?)""",
            (lease["work_id"],lease["epoch"],time.time()))
        conn.execute("""UPDATE explorations SET status=CASE WHEN EXISTS(
            SELECT 1 FROM exploration_events WHERE work_id=? AND kind='candidate') THEN 'CANDIDATE' ELSE 'OPEN' END
            WHERE work_id=?""", (lease["work_id"],lease["work_id"]))


def require_operation(row, operation):
    if operation not in json.loads(row["operations"]):
        raise PermissionError("subtree write grant required for this operation")
    if time.time() >= row["created_at"] + 60 * row["minutes"]:
        raise PermissionError("formal subtree grant expired")


def configure(conn, task_id, enabled, active_limit=None, draft_limit=None):
    from .service import _identity
    if _identity.get()[0] != "admin":
        raise PermissionError("only an admin can configure collaborative exploration")
    check_credential(conn, _identity.get()[1])
    if type(enabled) is not bool:
        raise ValueError("exploration_enabled must be boolean")
    prior = conn.execute("SELECT * FROM exploration_settings WHERE task_id=?", (task_id,)).fetchone()
    active = integer(active_limit if active_limit is not None else (prior["max_active"] if prior else 8),
                     "exploration_active_limit", 100)
    drafts = integer(draft_limit if draft_limit is not None else (prior["draft_limit"] if prior else 32),
                     "exploration_draft_limit", 10000, 0)
    conn.execute("""INSERT INTO exploration_settings(task_id,enabled,max_active,draft_limit)
        VALUES(?,?,?,?) ON CONFLICT(task_id) DO UPDATE SET enabled=excluded.enabled,
        max_active=excluded.max_active,draft_limit=excluded.draft_limit""", (task_id, enabled, active, drafts))
    if prior and prior["enabled"] and not enabled:
        conn.execute("""UPDATE exploration_grants SET handoff_until=MIN(handoff_until,?) WHERE work_id IN
            (SELECT work_id FROM explorations WHERE task_id=?)""", (time.time() + HANDOFF_GRACE_SECONDS, task_id))
        conn.execute("""INSERT INTO exploration_events(work_id,operator,agent,epoch,kind,content,created_at)
            SELECT work_id,?,?,epoch,'stopped','Exploration disabled by administrator',?
            FROM explorations WHERE task_id=? AND status IN ('OPEN','LEASED','CANDIDATE')""",
            (_identity.get()[1] or "admin", "host", time.time(), task_id))
        conn.execute("""UPDATE explorations SET status='STOPPED'
            WHERE task_id=? AND status IN ('OPEN','LEASED','CANDIDATE')""", (task_id,))


class ExplorationService:
    def exploration_available(self):
        with self.db.transaction(write=False) as conn:
            return conn.execute("SELECT 1 FROM exploration_settings JOIN tasks USING(task_id) WHERE enabled=1 AND status='ACTIVE' LIMIT 1").fetchone() is not None

    def authenticate_exploration(self, secret, static_credentials):
        with self.db.transaction(write=False) as conn:
            now = time.time()
            row = conn.execute("""SELECT g.*,w.epoch AS current_epoch,w.status,w.expires_at,s.enabled,
                    w.version,n.version AS current_version,n.status AS node_status,t.status AS task_status
                FROM exploration_grants g JOIN explorations w USING(work_id)
                JOIN exploration_settings s USING(task_id) JOIN nodes n ON n.node_id=w.node_id
                JOIN tasks t ON t.task_id=w.task_id WHERE g.credential=? AND g.handoff_until>?""", (digest(secret), now)).fetchone()
            if not row:
                return None
            active = any(identity[2] == row["operator"] and digest(key) == row["parent_credential"]
                         for key, identity in static_credentials.items())
            if not active:
                active = conn.execute("""SELECT 1 FROM member_tokens WHERE token_hash=? AND member_id=?
                    AND revoked_at IS NULL""", (row["parent_credential"], row["operator"])).fetchone()
            if active:
                live = (row["epoch"] == row["current_epoch"] and row["status"] == "LEASED"
                        and row["expires_at"] > now and current_target(row))
                return row["operator"], (row["work_id"], row["epoch"]), not live
        return None

    def delegate_exploration(self, task_id, node_id, agent_id, directions, assigned_to=None,
                             allow_apply=False, available_minutes=30, token_budget=8000, operations=None):
        author = participant(agent_id)
        if not isinstance(directions, list) or not 1 <= len(directions) <= 8:
            raise ValueError("supply one to eight research directions")
        directions = [text_field(value, "direction") for value in directions]
        self._check_proposal_fields(directions)
        if assigned_to is not None:
            assigned_to = member_identifier(assigned_to)
        if type(allow_apply) is not bool or (allow_apply and not assigned_to):
            raise ValueError("subtree execution requires a named assignee")
        if operations is None:
            operations = list(OPERATIONS) if allow_apply else []
        if (not isinstance(operations, list) or len(operations) > len(OPERATIONS) or any(op not in OPERATIONS for op in operations)
                or len(set(operations)) != len(operations)):
            raise ValueError("operations must be a list of distinct adopt, guide, or route permissions")
        if operations and not assigned_to:
            raise ValueError("subtree operations require a named assignee")
        encoded_operations = json.dumps(sorted(operations))
        minutes = integer(available_minutes, "available_minutes", 1440)
        budget = integer(token_budget, "token_budget", 2**31 - 1)
        with self.db.transaction() as conn:
            manager(conn, task_id, owner_only=bool(operations))
            target = self._node(conn, node_id)
            settings = conn.execute("""SELECT enabled FROM exploration_settings JOIN tasks USING(task_id)
                WHERE task_id=? AND status='ACTIVE'""", (task_id,)).fetchone()
            if (target["task_id"] != task_id or not settings or not settings[0]
                    or target["status"] in ("PRUNED", "VERIFIED")):
                raise ValueError("active research target required")
            ids = []
            for direction in directions:
                previous = conn.execute("""SELECT * FROM explorations WHERE node_id=? AND version=? AND direction=?
                    AND status IN ('OPEN','LEASED','CANDIDATE') ORDER BY work_id LIMIT 1""",
                    (node_id, target["version"], direction)).fetchone()
                if previous:
                    if (previous["assigned_to"], previous["operations"], previous["minutes"], previous["token_budget"]) != (
                            assigned_to, encoded_operations, minutes, budget):
                        raise ValueError("duplicate research direction with different assignment or budget")
                    ids.append(previous["work_id"])
                    continue
                ids.append(conn.execute("""INSERT INTO explorations(task_id,node_id,version,direction,
                    delegated_by,planner_agent,assigned_to,operations,minutes,token_budget,created_at)
                    VALUES(?,?,?,?,?,?,?,?,?,?,?)""", (task_id, node_id, target["version"], direction, author,
                    agent_id, assigned_to, encoded_operations, minutes, budget, time.time())).lastrowid)
        return {"work_ids": ids}

    def claim_exploration(self, work_id, agent_id, available_minutes=None, token_budget=None):
        member = participant(agent_id)
        with self.db.transaction() as conn:
            check_credential(conn, member)
            row = work(conn, work_id)
            current(row)
            if row["assigned_to"] not in (None, member):
                raise PermissionError("exploration is assigned to another member")
            now = time.time()
            if row["status"] != "OPEN" and not (row["status"] == "LEASED" and row["expires_at"] <= now):
                raise ValueError("exploration is unavailable")
            active = """ FROM explorations w JOIN nodes n ON n.node_id=w.node_id
                JOIN tasks t ON t.task_id=w.task_id
                WHERE w.status='LEASED' AND w.expires_at>? AND w.version=n.version
                    AND n.status NOT IN ('PRUNED','VERIFIED') AND t.status='ACTIVE'"""
            if conn.execute("SELECT count(*)" + active + " AND operator=?", (now, member)).fetchone()[0] >= 2:
                raise ValueError("operator research concurrency limit")
            cap = conn.execute("SELECT max_active FROM exploration_settings WHERE task_id=?", (row["task_id"],)).fetchone()[0]
            if conn.execute("SELECT count(*)" + active + " AND w.task_id=?", (now, row["task_id"])).fetchone()[0] >= cap:
                raise ValueError("task research concurrency limit")
            minutes = row["minutes"] if available_minutes is None else integer(available_minutes, "available_minutes", row["minutes"])
            remaining = row["token_budget"] - row["tokens_used"]
            if remaining <= 0:
                raise ValueError("work item token budget exhausted")
            budget = remaining if token_budget is None else integer(token_budget, "token_budget", remaining)
            secret = "pmx_" + secrets.token_urlsafe(32)
            deadline = now + 60 * minutes
            expires = min(now + self.db.lease_ttl, deadline)
            conn.execute("""UPDATE explorations SET operator=?,agent=?,epoch=epoch+1,status='LEASED',
                expires_at=?,deadline=?,claimed_budget=?,lease_tokens_used=0 WHERE work_id=?""",
                (member, agent_id, expires, deadline, budget, work_id))
            claimed = work(conn, work_id)
            if parent_secret.get():
                conn.execute("""INSERT INTO exploration_grants VALUES(?,?,?,?,?,?)""",
                             (digest(secret), work_id, claimed["epoch"], member, parent_secret.get(), expires + HANDOFF_GRACE_SECONDS))
            event(conn, claimed, agent_id, "claimed", json.dumps({"token_budget": budget, "deadline": deadline}))
            return {"work_id": work_id, "task_id": row["task_id"], "node_id": row["node_id"], "version": row["version"],
                    "epoch": claimed["epoch"], "expires_at": expires, "token_budget": budget,
                    "delegation_token": secret if parent_secret.get() else None}

    def renew_exploration(self, work_id, agent_id, epoch):
        with self.db.transaction() as conn:
            row = work(conn, work_id)
            holder(conn, row, agent_id, epoch)
            expires = min(time.time() + self.db.lease_ttl, row["deadline"])
            conn.execute("UPDATE explorations SET expires_at=? WHERE work_id=?", (expires, work_id))
            conn.execute("UPDATE exploration_grants SET handoff_until=? WHERE work_id=? AND epoch=?",
                         (expires + HANDOFF_GRACE_SECONDS, work_id, epoch))
            return {"expires_at": expires}

    def list_exploration(self, task_id=None, work_id=None, since_id=0, limit=30, decisions_only=False, after_work_id=0):
        from .service import PEER_POLICY, spotlight_untrusted
        member = participant()
        if type(decisions_only) is not bool:
            raise ValueError("decisions_only must be boolean")
        integer(since_id, "since_id", 2**63 - 1, 0)
        integer(after_work_id, "after_work_id", 2**63 - 1, 0)
        integer(limit, "limit", 100)
        nonce = secrets.token_hex(16)
        with self.db.transaction(write=False) as conn:
            if not research_session.get():
                check_credential(conn, member)
            if work_id is not None:
                order = work(conn, work_id)
                if task_id is not None and task_id != order["task_id"]:
                    raise ValueError("work item belongs to another task")
                task_id = order["task_id"]
                scope = research_session.get()
                if scope:
                    holder(conn, order, order["agent"], scope[1])
            elif research_session.get():
                raise PermissionError("delegated reads require work_id")
            if task_id is None:
                rows = conn.execute("""SELECT s.task_id,t.owner_planner FROM exploration_settings s
                    JOIN tasks t USING(task_id) WHERE s.enabled AND t.status='ACTIVE' ORDER BY s.task_id""")
                return {"tasks": [dict(row) for row in rows]}
            if decisions_only:
                manager(conn, task_id)
                rows = conn.execute("""SELECT d.*, MIN(e.event_id) AS first_event, COUNT(*) AS reports FROM exploration_decisions d
                    JOIN exploration_events e USING(decision_id) WHERE d.task_id=? AND d.resolved_by IS NULL
                    GROUP BY d.decision_id HAVING MIN(e.event_id)>? ORDER BY first_event LIMIT ?""", (task_id, since_id, limit))
                decisions = [dict(r) for r in rows]
                for d in decisions:
                    d["obstacle"] = spotlight_untrusted(d["obstacle"], nonce)
                    reports = conn.execute("""SELECT event_id,work_id,target_work,operator FROM exploration_events
                        WHERE decision_id=? ORDER BY event_id LIMIT 100""", (d["decision_id"],)).fetchall()
                    d["participants"] = sorted({report["operator"] for report in reports})
                    d["work_ids"] = sorted({wid for report in reports for wid in
                                           (report["work_id"], report["target_work"]) if wid is not None})
                    d["event_ids"] = [report["event_id"] for report in reports]
                    d["reports_truncated"] = d["reports"] > len(reports)
                return {"decisions": decisions, "untrusted_data_delimiter": f"PM_UNTRUSTED_{nonce}",
                        "peer_policy": PEER_POLICY}
            only = " AND w.work_id=?" if work_id is not None else ""
            args = (work_id,) if work_id is not None else ()
            orders = conn.execute("""SELECT w.work_id,w.node_id,w.version,w.direction,w.delegated_by,w.planner_agent,
                w.assigned_to,w.operations,w.minutes,w.token_budget,w.claimed_budget,w.tokens_used,w.lease_tokens_used,
                w.operator,w.agent,w.epoch,w.expires_at,w.deadline,
                CASE WHEN w.operations!='[]' THEN w.created_at + 60*w.minutes END AS scope_expires_at,
                CASE WHEN w.status IN ('OPEN','LEASED','CANDIDATE') AND (n.version!=w.version OR
                    n.status IN ('VERIFIED','PRUNED') OR t.status!='ACTIVE') THEN 'SUPERSEDED'
                    WHEN w.status='LEASED' AND w.expires_at<=? THEN 'OPEN' ELSE w.status END AS status,
                n.version AS current_version,n.statement FROM explorations w JOIN nodes n USING(node_id) JOIN tasks t ON t.task_id=w.task_id
                WHERE w.task_id=? AND w.work_id>?""" + only + " ORDER BY w.work_id LIMIT ?",
                (time.time(), task_id, after_work_id, *args, limit))
            orders = [dict(r) for r in orders]
            for order in orders:
                order["operations"] = json.loads(order["operations"])
                order["allow_apply"] = "adopt" in order["operations"]
                order["direction"] = spotlight_untrusted(order["direction"], nonce)
            candidate = ",e.candidate" if work_id is not None else ""
            delivery = "AND (e.work_id=? OR e.target_work=?)" if work_id is not None else ""
            recipients = (work_id, work_id) if work_id is not None else ()
            entries = conn.execute(f"""SELECT e.event_id,e.work_id,e.operator,e.agent,e.epoch,e.kind,e.content,
                    e.target_work,e.source_event,e.decision_id,e.tokens_used,e.created_at,w.node_id,w.version,
                    ref.kind AS source_kind,ref.operator AS source_operator,ref.agent AS source_agent,
                    ref.work_id AS source_work,ref.content AS source_content{candidate}
                FROM exploration_events e JOIN explorations w USING(work_id)
                LEFT JOIN exploration_events ref ON ref.event_id=e.source_event
                WHERE w.task_id=? AND e.event_id>? {delivery} ORDER BY e.event_id LIMIT ?""",
                (task_id, since_id, *recipients, limit))
            events = [dict(entry) for entry in entries]
            for entry in events:
                for field in ("content", "source_content", "candidate"):
                    if entry.get(field) is not None:
                        entry[field] = spotlight_untrusted(entry[field], nonce)
            return {"orders": orders, "events": events, "untrusted_data_delimiter": f"PM_UNTRUSTED_{nonce}",
                        "peer_policy": PEER_POLICY}

    def publish_exploration(self, work_id, agent_id, epoch, content, category="conjecture",
                            target_work=None, source_event=None, obstacle=None, tokens_used=None):
        member = participant(agent_id)
        integer(epoch, "epoch", 2**63 - 1)
        content = text_field(content, "content")
        self._check_proposal_fields([content, obstacle])
        if category not in ("conjecture", "observation", "question", "checkpoint", "blocked", "complete", "handoff"):
            raise ValueError("invalid research event category")
        with self.db.transaction() as conn:
            row = work(conn, work_id)
            if category == "handoff" and (not current_target(row) or row["status"] != "LEASED"
                    or row["epoch"] != epoch or row["expires_at"] <= time.time()):
                check_credential(conn, member, work_id=work_id, epoch=epoch)
                claimed = conn.execute("""SELECT content FROM exploration_events WHERE work_id=? AND operator=?
                    AND agent=? AND epoch=? AND kind='claimed'""", (work_id, member, agent_id, epoch)).fetchone()
                sent = conn.execute("""SELECT 1 FROM exploration_events WHERE work_id=? AND epoch=? AND kind='handoff'""",
                                    (work_id, epoch)).fetchone()
                if not claimed or sent or any(x is not None for x in (target_work, source_event, obstacle)):
                    raise PermissionError("one final handoff per former lease")
                if tokens_used is not None:
                    usage = conn.execute("""SELECT COALESCE(SUM(tokens_used),0) FROM exploration_events
                        WHERE work_id=? AND epoch=?""", (work_id, epoch)).fetchone()[0]
                    account_tokens(conn, row, epoch, tokens_used, json.loads(claimed["content"])["token_budget"], usage)
                return {"event_id": event(conn, {**row, "epoch": epoch}, agent_id, "handoff", content, tokens_used=tokens_used)}
            holder(conn, row, agent_id, epoch)
            account_tokens(conn, row, epoch, tokens_used, row["claimed_budget"], row["lease_tokens_used"])
            if target_work is not None and work(conn, target_work)["task_id"] != row["task_id"]:
                raise PermissionError("cross-task delivery denied")
            if source_event is not None:
                integer(source_event, "source_event", 2**63 - 1)
                reference = conn.execute("""SELECT w.task_id,e.work_id,e.target_work,
                        EXISTS(SELECT 1 FROM exploration_events inbox
                               WHERE inbox.target_work=? AND inbox.source_event=e.event_id) AS cited_in_inbox
                    FROM exploration_events e JOIN explorations w USING(work_id) WHERE e.event_id=?""",
                    (work_id, source_event)).fetchone()
                if not reference or reference["task_id"] != row["task_id"]:
                    raise PermissionError("source outside research scope")
                if (research_session.get() and work_id not in (reference["work_id"], reference["target_work"])
                        and not reference["cited_in_inbox"]):
                    raise PermissionError("source outside research scope")
            decision = None
            if obstacle is not None:
                key = " ".join(text_field(obstacle, "obstacle", 256).split())
                decision = conn.execute("""INSERT INTO exploration_decisions(task_id,node_id,version,obstacle)
                    VALUES(?,?,?,?) ON CONFLICT(task_id,node_id,version,obstacle) DO UPDATE SET obstacle=excluded.obstacle
                    RETURNING decision_id""", (row["task_id"], row["node_id"], row["version"], key)).fetchone()[0]
            eid = event(conn, row, agent_id, category, content, target=target_work, source=source_event, decision=decision, tokens_used=tokens_used)
            if category in ("blocked", "complete", "handoff"):
                state = "OPEN" if category == "handoff" else "CLOSED"
                conn.execute("UPDATE explorations SET status=? WHERE work_id=?", (state, work_id))
            return {"event_id": eid, "decision_id": decision}

    def resolve_exploration(self, decision_id, agent_id, resolution):
        integer(decision_id, "decision_id", 2**63 - 1)
        member = participant(agent_id)
        resolution = text_field(resolution, "resolution")
        self._check_proposal_fields([resolution])
        with self.db.transaction() as conn:
            row = conn.execute("SELECT * FROM exploration_decisions WHERE decision_id=?", (decision_id,)).fetchone()
            if not row:
                raise ValueError("unknown decision")
            manager(conn, row["task_id"], owner_only=True)
            changed = conn.execute("""UPDATE exploration_decisions SET resolved_by=?,resolution=?
                WHERE decision_id=? AND resolved_by IS NULL""", (member, resolution, decision_id)).rowcount
            if not changed:
                raise ValueError("decision already resolved")
            original = conn.execute("SELECT work_id FROM exploration_events WHERE decision_id=? ORDER BY event_id LIMIT 1",
                                    (decision_id,)).fetchone()
            event(conn, work(conn, original[0]), agent_id, "resolved", resolution, decision=decision_id)
            return {"decision_id": decision_id, "resolved_by": member}

    def check_exploration(self, work_id, agent_id, epoch, proof_body, helpers="", strict=False):
        from .service import scoped_fragment
        from .verifier_pool import verification_requester
        if type(strict) is not bool:
            raise ValueError("strict must be boolean")
        proof_body = scoped_fragment(proof_body, "proof_body")
        helpers = scoped_fragment(helpers, "helpers", empty=True)
        self._check_proposal_fields([proof_body, helpers])
        with self.db.transaction() as conn:
            row = work(conn, work_id)
            holder(conn, row, agent_id, epoch)
            node = self._node(conn, row["node_id"])
            if node["backend"] != self.verifier.backend:
                raise ValueError("research target backend mismatch")
            self._check_local_sandbox_policy()
            consume_compile(conn, row, agent_id, "check_requested")
        source, sig = obligation(self._name(node), node["statement"], self._imports(node["imports"], node["deps"]),
            proof_body, helpers=helpers, node_id=node["node_id"] if node["parent_node_id"] else None,
            deps=node["deps"], shared_prelude=node["shared_prelude"])
        target = f"ProofMesh.Node_{node['node_id']}.goal" if node["parent_node_id"] else node["module_name"]
        with verification_requester(participant(agent_id), authenticated=True):
            result = self.verifier.verify(source, sig, allow_sorry=not strict, target_module=node["module_name"],
                                          allowed_imports=node["allowed_imports"], audit_target=target)
        with self.db.transaction() as conn:
            holder(conn, work(conn, work_id), agent_id, epoch)
            verified = strict and result.ok and result.compiler_checked and result.backend == "lean"
            receipt = json.dumps({
                "ok": result.ok, "compiler_checked": result.compiler_checked, "backend": result.backend,
                "strict": strict, "duration_ms": result.duration_ms, "node_id": node["node_id"],
                "version": node["version"], "proof_body": proof_body, "helpers": helpers,
            })
            eid = event(conn, row, agent_id, "lean_verified" if verified else "draft_check", receipt)
        return {"event_id": eid, "ok": result.ok, "errors": result.errors, "lean_verified": verified}

    def submit_exploration_candidate(self, work_id, agent_id, epoch, rationale, child_specs, glue_proof,
                                     glue_helpers="", target_node_id=None, keep_children=None):
        from .service import replan_children, scoped_fragment
        rationale = text_field(rationale, "rationale")
        glue_proof = scoped_fragment(glue_proof, "glue_proof")
        glue_helpers = scoped_fragment(glue_helpers, "glue_helpers", empty=True)
        self._check_proposal_fields([rationale, child_specs, glue_proof, glue_helpers])
        with self.db.transaction() as conn:
            row = work(conn, work_id)
            holder(conn, row, agent_id, epoch)
            if not isinstance(child_specs, list) or not 1 <= len(child_specs) <= 8:
                raise ValueError("candidate requires 1 to 8 children")
            target_node_id = target_node_id or row["node_id"]
            versions = subtree_target(conn, row, target_node_id)
            node = self._node(conn, target_node_id)
            replan_children(conn, node, keep_children, child_specs, self._imports(node["imports"], node["deps"]))
            payload = json.dumps({
                "target_node_id": target_node_id, "target_version": node["version"], "ancestor_versions": versions,
                "child_specs": child_specs, "glue_proof": glue_proof, "glue_helpers": glue_helpers,
                "keep_children": keep_children,
            })
            eid = event(conn, row, agent_id, "candidate", rationale, candidate=payload)
            # Only a pre-authorized executor needs to retain its short-lived lease.
            if "adopt" not in json.loads(row["operations"]):
                conn.execute("UPDATE explorations SET status='CANDIDATE' WHERE work_id=?", (work_id,))
            return {"candidate_id": eid}

    def apply_exploration_candidate(self, work_id, agent_id, candidate_id, epoch=None):
        participant(agent_id)
        guard = Adoption(work_id, agent_id, candidate_id, epoch)
        with self.db.transaction(write=False) as conn:
            _, candidate = self._research_admission(conn, guard)
        payload = json.loads(candidate["candidate"])
        target = payload.pop("target_node_id")
        payload.pop("target_version")
        payload.pop("ancestor_versions")
        return self._replan(target, **payload, research=guard)

    def _research_admission(self, conn, guard):
        work_id, agent_id, candidate_id, epoch = guard
        integer(candidate_id, "candidate_id", 2**63 - 1)
        row = work(conn, work_id)
        current(row)
        candidate = conn.execute("""SELECT * FROM exploration_events WHERE event_id=?
            AND work_id=? AND kind='candidate'""", (candidate_id, work_id)).fetchone()
        if epoch is not None:
            holder(conn, row, agent_id, epoch)
            require_operation(row, "adopt")
        else:
            manager(conn, row["task_id"], owner_only=True)
        if not candidate or row["status"] not in ("LEASED", "CANDIDATE"):
            raise ValueError("no current candidate")
        if epoch is not None and (candidate["epoch"] != epoch or candidate["agent"] != agent_id
                                  or candidate["operator"] != participant(agent_id)):
            raise PermissionError("no execution grant for this candidate")
        payload = json.loads(candidate["candidate"])
        if epoch is not None and any(spec.get("min_tier") or spec.get("preferred_tier")
                                     or spec.get("difficulty", "normal") != "normal" for spec in payload["child_specs"]):
            require_operation(row, "route")
        target_id = payload["target_node_id"]
        if subtree_target(conn, row, target_id) != payload["ancestor_versions"]:
            raise ValueError("candidate target or ancestor version changed")
        target = self._node(conn, target_id)
        if target["version"] != payload["target_version"] or target["status"] not in ("OPEN", "NEEDS_REPLAN", "DECOMPOSED"):
            raise ValueError("candidate target changed or is unavailable")
        direct = {r[0] for r in conn.execute("SELECT node_id FROM nodes WHERE parent_node_id=? AND status!='PRUNED'",
                                              (target_id,))}
        if epoch is not None and (target["status"] != "OPEN" or direct):
            raise PermissionError("direct subtree execution requires an open leaf")
        if direct - set(payload["keep_children"] or []):
            raise ValueError("use the existing replan review workflow to replace existing branches")
        return row, candidate

    def guide_exploration_node(self, work_id, agent_id, epoch, node_id, version, guidance=None,
                               difficulty=None, min_tier=None, preferred_tier=None):
        from .service import routing_fields
        with self.db.transaction() as conn:
            row = work(conn, work_id)
            holder(conn, row, agent_id, epoch)
            route = any(v is not None for v in (difficulty, min_tier, preferred_tier))
            if guidance is None and not route:
                raise ValueError("supply guidance or a routing change")
            if guidance is not None:
                require_operation(row, "guide")
            if route:
                require_operation(row, "route")
            integer(version, "version", 2**63 - 1)
            subtree_target(conn, row, node_id)
            node = self._node(conn, node_id)
            if node["version"] != version or node["status"] in ("VERIFIED", "PRUNED"):
                raise ValueError("target version is no longer writable")
            if guidance is not None:
                guidance = text_field(guidance, "guidance")
                self._check_proposal_fields([guidance])
                conn.execute("UPDATE nodes SET planner_guidance=? WHERE node_id=?", (guidance, node_id))
            if route:
                fields = routing_fields(difficulty or node["difficulty"],
                    node["min_tier"] if min_tier is None else min_tier or None,
                    node["preferred_tier"] if preferred_tier is None else preferred_tier or None)
                conn.execute("""UPDATE nodes SET difficulty=:difficulty,min_tier=:min_tier,preferred_tier=:preferred_tier
                                WHERE node_id=:node_id""", {**fields, "node_id": node_id})
            change = {"node_id": node_id, "version": version}
            if guidance is not None:
                change["guidance"] = guidance
            if route:
                change.update(fields)
            return {"event_id": event(conn, row, agent_id, "guidance", json.dumps(change))}
