"""Retry semantics for Host admission transport errors (#413 §6)."""

from __future__ import annotations

import http.client

import pytest

from proofmesh import worker


def test_load_host_admission_retries_malformed_status_lines(monkeypatch):
    calls: list = []

    def flaky(url, token, path):
        calls.append(path)
        raise http.client.BadStatusLine("garbage status line")

    monkeypatch.setattr(worker, "request_host_json", flaky)
    monkeypatch.setattr(worker.time, "sleep", lambda *_args: None)
    with pytest.raises(ValueError) as excinfo:
        worker.load_host_admission("http://host.invalid", "tok", once=True)
    assert len(calls) == worker.ONCE_ADMISSION_RETRIES + 1
    assert "unavailable" in str(excinfo.value)


def test_load_host_admission_still_raises_permanent_errors(monkeypatch):
    calls: list = []

    def permanent(url, token, path):
        calls.append(path)
        raise ValueError("configuration error")

    monkeypatch.setattr(worker, "request_host_json", permanent)
    monkeypatch.setattr(worker.time, "sleep", lambda *_args: None)
    with pytest.raises(ValueError, match="configuration error"):
        worker.load_host_admission("http://host.invalid", "tok", once=True)
    assert len(calls) == 1