"""Contract for transport-error handling in Host admission retries (#413 §6).

Permanent http.client failures (malformed or invalid responses) exit the
admission loop on the first attempt; only the narrow transient transport
family is retried. Truncated-body (IncompleteRead) retry is tracked in #455
and is deliberately not duplicated here.
"""

from __future__ import annotations

import http.client
import urllib.error

import pytest

from proofmesh import worker


@pytest.mark.parametrize(
    "error",
    [
        http.client.BadStatusLine("not a valid status line"),
        http.client.InvalidURL("invalid url"),
        http.client.LineTooLong("status line too long"),
    ],
)
def test_admission_permanent_http_errors_exit_on_first_attempt(error, monkeypatch):
    calls: list = []

    def permanent(url, token, path):
        calls.append(path)
        raise error

    monkeypatch.setattr(worker, "request_host_json", permanent)
    monkeypatch.setattr(worker.time, "sleep", lambda *_args: None)
    with pytest.raises(type(error)):
        worker.load_host_admission("http://host.invalid", "tok", once=False)
    assert calls == ["/api/verifiers/admission"]


def test_admission_retries_transient_transport_causes(monkeypatch):
    calls: list = []

    def transient(url, token, path):
        calls.append(path)
        raise urllib.error.URLError(ConnectionRefusedError("connection refused"))

    monkeypatch.setattr(worker, "request_host_json", transient)
    monkeypatch.setattr(worker.time, "sleep", lambda *_args: None)
    with pytest.raises(ValueError, match="unavailable"):
        worker.load_host_admission("http://host.invalid", "tok", once=True)
    assert len(calls) == worker.ONCE_ADMISSION_RETRIES + 1