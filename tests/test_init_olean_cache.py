"""Offline setup contract. Never create a repository in CI."""
import base64
from pathlib import Path
import subprocess
import sys

import pytest

from scripts import init_olean_cache as init
from scripts import publish_github_oleans as pub


def test_setup_only_installs_text_in_a_pull_request():
    assert init.REPO == pub.PRIVATE
    files = init.templates(Path.cwd())
    assert set(files) == {".gitignore", ".github/workflows/publish-oleans.yml", "scripts/publish_github_oleans.py"}
    installed = {}
    prefix = "/repos/" + init.REPO
    immutable = False

    def request(method, path, data=None):
        nonlocal immutable
        if path == "/orgs/ProofMesh-org/repos":
            assert method == "POST" and data == dict(name=init.REPO.split("/")[1], private=True, auto_init=True)
            return dict(full_name=init.REPO, private=True, visibility="private", default_branch="main")
        assert path.startswith(prefix)
        route = path.removeprefix(prefix)
        if route == "/immutable-releases":
            if method == "PUT":
                immutable = True
                return {}
            assert method == "GET"
            return dict(enabled=immutable)
        assert immutable
        if route == "/git/ref/heads/main":
            assert method == "GET"
            return {"object": {"sha": "a" * 40}}
        if route == "/git/refs":
            assert method == "POST" and data == dict(ref="refs/heads/" + init.BRANCH, sha="a" * 40)
            return {}
        if route.startswith("/contents/"):
            assert method == "PUT" and data["branch"] == init.BRANCH != "main"
            installed[route.removeprefix("/contents/")] = base64.b64decode(data["content"]).decode()
            return {}
        assert method == "POST" and route == "/pulls"
        assert data["head"] == init.BRANCH and data["base"] == "main"
        return {"html_url": "review"}

    assert init.create(files, request) == "review"
    assert installed == files


@pytest.mark.parametrize("bad", ["collision", "public", "mutable"])
def test_setup_stops_before_writing_files(bad):
    def request(method, path, data=None):
        if path.startswith("/orgs/"):
            if bad == "collision":
                raise subprocess.CalledProcessError(1, ["gh"])
            return dict(full_name=init.REPO, private=bad != "public", visibility="private", default_branch="main")
        assert bad == "mutable" and path.endswith("/immutable-releases")
        return dict(enabled=False)

    with pytest.raises((ValueError, subprocess.CalledProcessError)):
        init.create(init.templates(Path.cwd()), request)


def test_default_setup_does_not_invoke_gh(monkeypatch, capsys):
    monkeypatch.setattr(sys, "argv", ["init_olean_cache.py"])
    monkeypatch.setattr(subprocess, "run", pytest.fail)
    init.main()
    assert "Offline only" in capsys.readouterr().out
