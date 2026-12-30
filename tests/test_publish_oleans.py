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
    doc = {"schema_version": 1, "slice": "base", "module_count": 1, "task_id": "Demo",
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
    if bad == "long_id":
        doc["task_id"] = "题" * 171
    if bad == "path":
        doc["shards"][0]["asset_name"] = "../x"
    raw = json.dumps(doc).encode()
    (tmp_path / pub.MANIFEST).write_bytes(raw)
    return pub.sha(raw)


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
    reg = pub.publish(tmp_path, assets(tmp_path), "v1", public, send=server)
    assert reg["task_id"] == (None if public else "Demo")
    assert reg["total_bytes"] == sum(a["size"] for a in server.assets.values())
    assert json.loads(pub.base64.b64decode(server.index)) == reg


@pytest.mark.parametrize("case", ["link", "../x.olean", "/x.olean", "digest", "member",
                                  "path", "private", "extra", "pin", "task_module", "missing_kind", "long_id"])
def test_reject_before_network(tmp_path, case):
    pin = assets(tmp_path, case)
    with pytest.raises(pub.PublishError):
        pub.publish(tmp_path, "0"*64 if case == "pin" else pin, "v1", True, send=pytest.fail)


@pytest.mark.parametrize("case", ["exists", "visibility", "mutable", "hash", "seal", "index"])
def test_halt_at_failed_gate(tmp_path, case):
    server = Server(case)
    with pytest.raises(pub.PublishError):
        pub.publish(tmp_path, assets(tmp_path), "v1", send=server)
    if case != "index":
        assert server.index is None
    if case not in ("seal", "index"):
        assert server.draft


def test_manual_release_workflow():
    wf = yaml.load(Path(".github/workflows/publish-oleans.yml").read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
    assert list(wf["on"]) == ["workflow_dispatch"] and wf["permissions"] == {"contents": "read"}
    job = wf["jobs"]["release"]
    assert "repository.private" in job["if"] and job["environment"] == "olean-publish"
    build, publish = job["steps"][-2:]
    assert "--network=none" in build["run"] and "PUBLISH_TOKEN" not in str(build)
    assert "--publish" in publish["run"] and "PUBLISH_TOKEN" in str(publish)
    assert not any("upload-artifact" in str(step) for step in job["steps"])
