from contextlib import closing
import pytest
from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.model_tiers import classify_model, tier_catalog_payload, validate_member_tier_overrides
from proofmesh.verifier import Verifier


def test_pending_models_and_exact_alias():
    assert classify_model('GPT-6.2astra')['canonical_model'] == 'gpt-6.2-astra'
    assert classify_model('gpt-6.2astra-mini')['tier'] == 'U'
    assert {'step-5', 'step-5-preview', 'glm-5.4'} <= set(tier_catalog_payload()['tiers']['U']['models'])


def test_member_exception_uses_identity_and_updates_live():
    with closing(ProofMeshDB(':memory:')) as db:
        service = ProofMeshService(db, Verifier('mock'))
        service.member_tier_overrides = validate_member_tier_overrides({'alice': {'step-5': 'A'}})
        with authenticated_as('prover', 'alice'):
            assert service.get_model_tiers('step-5')['classification']['tier'] == 'A'
            assert service.get_dispatch_queue(model_id='step-5')['caller_tier'] == 'A'
        with authenticated_as('prover', 'bob'):
            assert service.get_model_tiers('step-5')['classification']['tier'] == 'U'
        service.member_tier_overrides = {}
        with authenticated_as('prover', 'alice'):
            assert service.get_model_tiers('step-5')['classification']['tier'] == 'U'
    with pytest.raises(ValueError):
        validate_member_tier_overrides({'alice': {'gpt-*': 'S'}})


@pytest.mark.parametrize("automatic", [True, False])
def test_cross_member_skeleton_uses_submission_tier(automatic):
    with closing(ProofMeshDB(':memory:')) as db:
        svc = ProofMeshService(db, Verifier('mock'))
        svc.create_task('Conjectures.Demo.Cross', 'True', task_id='cross', root_node_id='root')
        svc.member_tier_overrides = {'alice': {'step-5': 'A'}, 'bob': {'step-5': 'C'}}
        with authenticated_as('prover', 'alice'):
            claim = svc.claim_node('root', 'alice', model_id='step-5')
            receipt = svc.submit_skeleton('root', 'alice', 'by have h : 0 = 0 := by sorry; trivial',
                                          lease_epoch=claim['lease_epoch'], submission_id='split')
        hole = receipt['holes'][0]['node_id']
        with authenticated_as('prover', 'bob'):
            claim = (svc.claim_next_node('bob', model_id='step-5') if automatic else
                     svc.claim_node(hole, 'bob', model_id='step-5'))
            assert claim['node_id'] == hole
