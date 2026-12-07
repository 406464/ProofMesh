from contextlib import closing
import pytest
from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.verifier import Verifier


def test_pause_blocks_manual_and_automatic_claim_and_preserves_checkpoint():
    with closing(ProofMeshDB(':memory:')) as db:
        svc = ProofMeshService(db, Verifier('mock'))
        svc.create_task('Conjectures.Demo.Pause', 'True', task_id='pause',root_node_id='root')
        svc.claim_node('root','alice',model_id='gpt-6.2-astra')
        svc.save_checkpoint('root','alice',partial_code='by trivial')
        svc.set_node_dispatch(['root'],True,'missing input','MISSING_IMPORT',force_release=True)
        assert not svc.claim_next_node('bob',model_id='gpt-6.2-astra')['dispatched']
        with pytest.raises(ValueError,match='dispatch paused'):
            svc.claim_node('root','bob',model_id='gpt-6.2-astra')
        with authenticated_as('prover','alice'):
            with pytest.raises(PermissionError):
                svc.set_node_dispatch(['root'],False)
        svc.set_node_dispatch(['root'],False)
        claim=svc.claim_node('root','bob',model_id='gpt-6.2-astra')
        assert claim['draft_checkpoint']
