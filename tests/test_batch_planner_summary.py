import json
from contextlib import closing
import pytest
from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.metacognition import parse_guidance_meta
from proofmesh.verifier import Verifier


def test_summary_is_bounded_and_has_no_statement_or_guidance():
    with closing(ProofMeshDB(':memory:')) as db:
        svc = ProofMeshService(db, Verifier('mock'))
        svc.create_task('Conjectures.Demo.Summary','True',task_id='summary',root_node_id='root')
        svc.set_node_guidance('root', 'private prose')
        response = svc.get_task_summary('summary',limit=1)
        assert response['counts'] == {'OPEN':1}
        assert response['nodes'][0]['node_id'] == 'root'
        assert response['nodes'][0]['has_guidance'] == 1
        assert 'private prose' not in json.dumps(response) and 'statement' not in response['nodes'][0]
        with authenticated_as('prover','alice'):
            with pytest.raises(PermissionError):
                svc.get_task_summary('summary')
        with pytest.raises(ValueError):
            svc.get_task_summary('summary',limit=201)


def test_bilingual_meta_contract():
    chinese = parse_guidance_meta('[meta] 档位: S；伪证: check；退出: stop')
    english = parse_guidance_meta('[meta] expected_tier=S | falsification=check | exit_condition=stop')
    for key in ('expected_tier','falsification','exit_condition'):
        assert chinese[key] == english[key]


def test_math_bars_and_partial_field_names():
    meta = parse_guidance_meta("[meta] 伪证: 验证 |x| ≤ 1；退出: 停止")
    assert meta["falsification"] == "验证 |x| ≤ 1"
    assert meta["exit_condition"] == "停止"
    assert parse_guidance_meta("[meta] no_exit_condition=none")["exit_condition"] is None


def test_summary_distinguishes_open_and_paused_siblings():
    from test_v20a_multi_planner_dispatch import task

    with closing(ProofMeshDB(':memory:')) as db:
        svc = ProofMeshService(db, Verifier('mock'))
        svc.create_task(**task('siblings', 2))
        svc.set_node_dispatch(['siblings0'], paused=True)
        rows = svc.get_task_summary('siblings', limit=2)['nodes']
        assert [(n['node_id'], n['status'], n['dispatch_paused']) for n in rows] == [
            ('siblings0', 'OPEN', 1), ('siblings1', 'OPEN', 0)]
