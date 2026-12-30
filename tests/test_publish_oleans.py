"""No credentials, external services or remote writes."""
import gzip
import io
import json
from pathlib import Path
import tarfile

import pytest
import yaml

from scripts import publish_github_oleans as pub


def assets(tmp_path, bad=None):
    tmp_path.mkdir()
    payload = b"synthetic"
    name = "Demo/Shared.olean"
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as bundle:
        member = tarfile.TarInfo(bad if bad in ("../x.olean", "/x.olean") else name)
        if bad == "link":
            member.type = tarfile.SYMTYPE
            member.linkname = "elsewhere"
        member.size = len(payload)
        bundle.addfile(member, io.BytesIO(payload))
    blob = gzip.compress(gzip.decompress(buf.getvalue())[:2048], mtime=0)
    shard = "part-0001.olean.tar.gz"
    (tmp_path / shard).write_bytes(blob)
    digest = pub.sha(payload)
    doc = {"schema_version": 1, "artifact_layout": "single-olean-v1",
           "slice": "base", "module_count": 1, "task_id": "Demo",
           "merge_version": 3, "lean_toolchain": "leanprover/lean4:v4.36.0",
           "approval_sha256": digest, "manifest_sha256": digest, "lake_manifest_sha256": digest,
           "dag_sha256": digest, "env_fingerprint_sha256": digest,
           "modules": [dict(module_name="Demo.Shared", approval_kind="BASE", path=name, size_bytes=len(payload),
                            olean_sha256=digest, source_sha256=digest, cache_key=digest,
                            deps_merkle_sha256=digest)],
           "shards": [dict(asset_name=shard, sha256=pub.sha(blob), size_bytes=len(blob))]}
    if bad == "extra":
        (tmp_path / "unlisted").write_bytes(b"x")
    if bad == "digest":
        doc["shards"][0]["sha256"] = digest
    if bad == "member":
        doc["modules"][0]["olean_sha256"] = "1" * 64
    if bad == "private":
        doc["slice"] = "allowlist"
    if bad == "task_module":
        doc["modules"][0]["approval_kind"] = "L1"
    if bad == "missing_kind":
        del doc["modules"][0]["approval_kind"]
    if bad == "missing_layout":
        del doc["artifact_layout"]
    if bad == "other_layout":
        doc["artifact_layout"] = "multi-file"
    if bad == "long_id":
        doc["task_id"] = "题" * 171
    if bad == "path":
        doc["shards"][0]["asset_name"] = "../x"
    review = {k: doc[k] for k in ("task_id", "merge_version", "lean_toolchain", "manifest_sha256",
                                 "dag_sha256", "lake_manifest_sha256", "env_fingerprint_sha256")}
    review["modules"] = {"Demo.Shared": dict(status="VERIFIED", kind="BASE",
                                              source_sha256=digest, olean_sha256=digest)}
    approved = json.dumps(review).encode()
    path = tmp_path.parent / "approval.json"
    path.write_bytes(approved)
    doc["approval_sha256"] = pub.sha(approved)
    raw = json.dumps(doc).encode()
    (tmp_path / pub.MANIFEST).write_bytes(raw)
    return pub.sha(raw), dict(approval=path, approval_pin=pub.sha(approved), expected_slice=doc["slice"])


class Server:
    def __init__(self, failure="", public=False):
        self.repo = pub.PUBLIC if public else pub.PRIVATE
        self.public = public
        self.failure = failure
        self.assets = {}
        self.draft = True
        self.index = None

    def __call__(self, method, url, data=None, *, missing=False):
        prefix = "/repos/" + self.repo
        assert url.startswith(prefix)
        path = url[len(prefix):]
        if missing:
            assert method == "GET"
            return {} if self.failure == "exists" else None
        if not path:
            return {"private": self.public if self.failure == "visibility" else not self.public,
                    "full_name": self.repo}
        if path == "/immutable-releases":
            return {"enabled": self.failure != "mutable"}
        if path == "/releases":
            assert method == "POST" and data["draft"]
            return {"id": 42, **data}
        if path.startswith("/releases/42/assets?"):
            assert method == "POST" and self.draft
            n = len(self.assets) + 1
            self.assets[n] = dict(id=n, state="uploaded", size=len(data), name=path.split("=")[1],
                                  digest="sha256:" + pub.sha(data) if self.failure != "hash" else "bad")
            return self.assets[n]
        if path.startswith("/releases/assets/"):
            return self.assets[int(path.split("/")[-1])]
        if path == "/releases/42":
            if method == "PATCH":
                self.draft = data["draft"]
            return dict(draft=self.draft, immutable=not self.draft and self.failure != "seal",
                        assets=list(self.assets.values()), tag_name="v1")
        assert path.startswith("/contents/manifests/") and path.endswith("/v1.json")
        assert len(self.assets) == 2 and not self.draft
        if method == "PUT":
            self.index = data["content"]
        return {"encoding": "base64", "content": self.index if self.failure != "index" else ""}


@pytest.mark.parametrize("public", [False, True])
def test_roundtrip(tmp_path, public):
    server = Server(public=public)
    pin, review = assets(tmp_path / "slice")
    reg = pub.publish(tmp_path / "slice", pin, "v1", public, send=server, **review)
    assert reg["task_id"] == (None if public else "Demo")
    assert reg["total_bytes"] == sum(a["size"] for a in server.assets.values())
    assert json.loads(pub.base64.b64decode(server.index)) == reg


def test_snapshot_id_namespaces_the_same_tag_by_repository(tmp_path):
    pin, review = assets(tmp_path / "slice")
    ids = []
    for public in (True, False, True):
        server = Server(public=public)
        pub.publish(tmp_path / "slice", pin, "v1", public, send=server, **review)
        entry = json.loads(pub.base64.b64decode(server.index))
        assert entry["release_tag"] == "v1"
        assert len(entry["snapshot_id"]) <= 128
        ids.append(entry["snapshot_id"])
    assert ids[0] == ids[2] and ids[0] != ids[1]


@pytest.mark.parametrize("case", ["link", "../x.olean", "/x.olean", "digest", "member",
                                  "path", "private", "extra", "pin", "task_module", "missing_kind", "long_id",
                                  "missing_layout", "other_layout"])
def test_reject_before_network(tmp_path, case):
    pin, review = assets(tmp_path / "slice", case)
    with pytest.raises(pub.PublishError):
        pub.publish(tmp_path / "slice", "0"*64 if case == "pin" else pin, "v1", True, send=pytest.fail, **review)


@pytest.mark.parametrize("bad", ["pin", "absent", "slice", "version", "env", "source", "artifact",
                                 "unlisted", "kind", "status", "missing_digest"])
def test_requires_independent_review_before_network(tmp_path, bad):
    root = tmp_path / "slice"
    pin, args = assets(root)
    approval = args["approval"]
    if bad == "pin":
        args["approval_pin"] = "1" * 64
    elif bad == "absent":
        args = dict.fromkeys(args)
    elif bad == "slice":
        args["expected_slice"] = "allowlist"
    else:
        # Manifest, payload and shard digests still agree with each other.
        review = json.loads(approval.read_bytes())
        entry = review["modules"]["Demo.Shared"]
        if bad == "version":
            review["merge_version"] += 1
        elif bad == "env":
            review["env_fingerprint_sha256"] = "1" * 64
        elif bad == "unlisted":
            review["modules"].clear()
        elif bad == "missing_digest":
            del entry["olean_sha256"]
        else:
            key = {"source": "source_sha256", "artifact": "olean_sha256", "kind": "kind", "status": "status"}[bad]
            entry[key] = {"kind": "GLUE", "status": "DRAFT"}.get(bad, "1" * 64)
        approval.write_bytes(json.dumps(review).encode())
        manifest = root / pub.MANIFEST
        doc = json.loads(manifest.read_bytes())
        doc["approval_sha256"] = args["approval_pin"] = pub.sha(approval.read_bytes())
        manifest.write_bytes(json.dumps(doc).encode())
        pin = pub.sha(manifest.read_bytes())
        pub.preflight(root, pin)
    with pytest.raises(pub.PublishError):
        pub.publish(root, pin, "v1", send=pytest.fail, **args)


@pytest.mark.parametrize("case", ["exists", "visibility", "mutable", "hash", "seal", "index"])
def test_halt_at_failed_gate(tmp_path, case):
    server = Server(case)
    pin, review = assets(tmp_path / "slice")
    with pytest.raises(pub.PublishError):
        pub.publish(tmp_path / "slice", pin, "v1", send=server, **review)
    if case != "index":
        assert server.index is None
    if case not in ("seal", "index"):
        assert server.draft


@pytest.mark.parametrize("stage", ["draft", "sealed"])
@pytest.mark.parametrize("change", ["name", "size", "digest", "state", "duplicate", "tag_name"])
def test_refuse_changed_release_even_when_asset_ids_match(tmp_path, change, stage):
    server = Server(public=True)
    pin, review = assets(tmp_path / "slice")

    def race(method, url, data=None, **kwargs):
        reply = server(method, url, data, **kwargs)
        if method == "GET" and url.endswith("/releases/42") and server.draft == (stage == "draft"):
            if change == "tag_name":
                reply["tag_name"] = "other"
            elif change == "duplicate":
                reply["assets"].append(reply["assets"][0])
            else:
                reply["assets"][1][change] = 42 if change == "size" else "changed"
        return reply

    with pytest.raises(pub.PublishError, match="release or assets changed"):
        pub.publish(tmp_path / "slice", pin, "v1", True, send=race, **review)
    assert server.index is None
    assert server.draft == (stage == "draft")


def test_manual_release_workflow():
    wf = yaml.load(Path(".github/workflows/publish-oleans.yml").read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
    assert list(wf["on"]) == ["workflow_dispatch"] and wf["permissions"] == {"contents": "read"}
    job = wf["jobs"]["release"]
    assert "repository.private" in job["if"] and job["environment"] == "olean-publish"
    build, publish = job["steps"][-2:]
    assert "--network=none" in build["run"] and "PUBLISH_TOKEN" not in str(build)
    assert "--publish" in publish["run"] and "PUBLISH_TOKEN" in str(publish)
    for step in (build, publish):
        assert "--approval reviewed/approval.json --approval-sha256" in step["run"]
        assert '--slice "$KIND"' in step["run"]
        assert "${{ vars.PM_APPROVAL_SHA256 }}" in step["env"].values()
    assert not any("upload-artifact" in str(step) for step in job["steps"])
