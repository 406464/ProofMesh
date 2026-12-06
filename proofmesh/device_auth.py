"""GitHub device flow and role-scoped ProofMesh service credentials."""
import base64
import hmac
import json
import secrets
import time
from urllib.parse import urlencode
from urllib.request import Request, build_opener

from . import github_auth
from .import_gap import NoRedirect
from .invites import digest, string
from .instances import release_issuer

PREFIX = "pm_device_"
SETUP = "pm_setup_"
VERIFIER_DEVICES = {"trusted_verifier", "draft_verifier"}


def github_request(url, *, form=None, token=None):
    headers = {"Accept": "application/json", "User-Agent": "ProofMesh"}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = Request(url, data=urlencode(form).encode() if form else None, headers=headers)
    try:
        with build_opener(NoRedirect()).open(req, timeout=10) as response:
            return json.load(response)
    except (OSError, ValueError) as exc:
        raise ConnectionError("GitHub device authorization unavailable") from exc


def start(app):
    result = github_request("https://github.com/login/device/code", form={"client_id": app.client_id})
    if not all(result.get(k) for k in ("device_code", "user_code", "expires_in", "interval")):
        raise ValueError("Enable Device Flow in the Host GitHub App")
    return {k: result[k] for k in ("device_code", "user_code", "expires_in", "interval")}


def poll(server, code):
    code = string(code, "device_code", 512)
    result = github_request("https://github.com/login/oauth/access_token", form={
        "client_id": server.github.client_id, "device_code": code,
        "grant_type": "urn:ietf:params:oauth:grant-type:device_code"})
    if result.get("error") in ("authorization_pending", "slow_down"):
        return {"status": result["error"]}
    if not result.get("access_token"):
        raise PermissionError("GitHub authorization expired or denied")
    profile = github_request("https://api.github.com/user", token=result["access_token"])
    uid, login = profile.get("id"), profile.get("login")
    if type(uid) is not int or not 0 < uid < 2**63 or not isinstance(login, str) or not login:
        raise PermissionError("invalid GitHub profile")
    setup = SETUP + secrets.token_urlsafe(32)
    with server.service.db.transaction() as conn:
        now = time.time()
        conn.execute("DELETE FROM github_sessions WHERE expires_at<=?", (now,))
        conn.execute("INSERT INTO github_sessions VALUES(?,?,?,?)", (digest(setup), uid, login, now + 900))
        conn.execute("UPDATE github_members SET login=? WHERE github_id=?", (login, uid))
    return dict(status="approved", setup_token=setup, device_token_version=1)


def available_roles(grants):
    roles = set(grants)
    if roles & {"planner", "admin"}:
        roles.update(("planner", "prover"))
    if roles & {"admin", "trusted_verifier", "verifier"}:
        roles.add("draft_verifier")
    if "admin" in roles:
        roles.add("trusted_verifier")
    return sorted(roles & {"planner", "prover", *VERIFIER_DEVICES})


def enrollment_token(setup, role, name):
    """Derive the device secret from the one-time high-entropy enrollment bearer."""
    context = json.dumps(["proofmesh-device-v1", role, name]).encode()
    mac = hmac.digest(setup.encode(), context, "sha256")
    return PREFIX + base64.urlsafe_b64encode(mac).rstrip(b"=").decode()


def activate_devices(server, bearer, devices):
    if not bearer.startswith(SETUP):
        raise PermissionError("device sign-in required")
    if not isinstance(devices, list) or not 1 <= len(devices) <= 3:
        raise ValueError("select one to three device roles")
    issued = {}
    with server.service.db.transaction() as conn:
        setup = github_auth.session(conn, digest(bearer))
        identity = github_auth.identity(setup)
        for spec in devices:
            if not isinstance(spec, dict):
                raise ValueError("expected device name and role")
            role = spec.get("role")
            device = string(spec.get("name"), "device name", 128)
            if not device.isprintable() or not identity or role not in available_roles(identity[1]):
                raise PermissionError("team membership does not grant the selected role")
            if role in issued or (role in VERIFIER_DEVICES and VERIFIER_DEVICES.intersection(issued)):
                raise ValueError("duplicate device role")
            if role in VERIFIER_DEVICES:
                other, = VERIFIER_DEVICES - {role}
                conn.execute("DELETE FROM github_devices WHERE github_id=? AND name=? AND role=?",
                             (setup["github_id"], device, other))
            old = conn.execute("SELECT token_hash FROM github_devices WHERE github_id=? AND name=? AND role=?",
                               (setup["github_id"], device, role)).fetchone()
            if old:
                release_issuer(conn, old["token_hash"])
            token = enrollment_token(bearer, role, device)
            conn.execute("""INSERT INTO github_devices(github_id,name,role,token_hash) VALUES(?,?,?,?)
                ON CONFLICT(github_id,name,role) DO UPDATE SET token_hash=excluded.token_hash""",
                (setup["github_id"], device, role, digest(token)))
            github_auth.audit(conn, identity[2], "authorize_device", setup["github_id"], identity[2])
            issued[role] = {"token": token, "member_id": identity[2], "role": role}
        conn.execute("DELETE FROM github_sessions WHERE session_hash=?", (digest(bearer),))
    return issued



def device_identity(conn, hashed):
    row = conn.execute("""SELECT d.role,m.roles,m.member_id FROM github_devices d JOIN github_members m USING(github_id)
        WHERE d.token_hash=?""", (hashed,)).fetchone()
    if row and row["role"] in available_roles(json.loads(row["roles"])):
        return row["role"], frozenset({row["role"]}), row["member_id"]
