"""Shared setup for table-driven tests."""
from contextlib import closing, contextmanager

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier


@contextmanager
def case_context(**inputs):
    """Keep the failing row visible, including when pytest.raises sees no exception."""
    try:
        yield
    except (Exception, pytest.fail.Exception) as error:
        error.add_note(f"Test case: {inputs!r}")
        raise


@contextmanager
def mock_service(path, **db_options):
    with closing(ProofMeshDB(path, **db_options)) as db:
        yield ProofMeshService(db, Verifier("mock"))


def leased_mock_task(db, task, agent):
    """Seed an existing lease before tests take manual control of a remote pool."""
    local = ProofMeshService(db, Verifier("mock"))
    local.create_task(**task)
    return local.claim_node(task["root_node_id"], agent, model_id="gpt-5.4")
