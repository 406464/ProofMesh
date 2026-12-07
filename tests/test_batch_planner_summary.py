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


def test_paused_count_tracks_task_and_filtered_queue_scope():
    from test_v20a_multi_planner_dispatch import task

    with closing(ProofMeshDB(':memory:')) as db:
        svc = ProofMeshService(db, Verifier('mock'), enable_metacognition=True)
        svc.create_task(**task('siblings', 3, tags=['math']))
        svc.create_task(**task('other', tags=['other']))
        svc.set_node_dispatch(['otherRoot'], paused=True)
        svc.claim_node('siblings0', 'alice', model_id='qwen4-max')

        def check(expected):
            queue = svc.get_dispatch_queue(model_id='qwen4-max', required_tags=['math'], limit=1)
            assert queue['paused_count'] == queue['active_tasks'][0]['paused_count'] == expected
            assert svc.get_dispatch_queue()['paused_count'] == expected + 1
            assert svc.get_task_overview('siblings')['paused_count'] == expected
            assert svc.get_task_summary('siblings', limit=1, offset=2)['paused_count'] == expected
            assert svc.get_metacognition_report('siblings')['summary']['paused_count'] == expected
            assert svc.get_cluster_live()['outcomes']['paused_count'] == expected + 1

        check(0)
        svc.set_node_dispatch(['siblings0', 'siblings1'], paused=True)
        check(2)
        assert svc.submit_proof('siblings0', 'alice', 'by trivial')['ok']
        check(1)
        svc.set_node_dispatch(['siblings1'], paused=False)
        check(0)


def test_summary_cursor_finds_changes_without_repeating_unchanged_nodes():
    with closing(ProofMeshDB(":memory:")) as db:
        svc = ProofMeshService(db, Verifier("mock"))
        svc.create_task("Conjectures.Demo.Summary", "True", task_id="batch", root_node_id="root")
        with db.transaction() as conn:
            conn.executemany("""INSERT INTO nodes(node_id,task_id,parent_node_id,statement,imports)
                VALUES(?,'batch','root','True','[]')""", [(f"leaf{i}",) for i in range(199)])
        first = svc.get_task_summary("batch")
        svc.set_node_guidance("leaf5", "Check boundary conditions")
        delta = svc.get_task_summary("batch", since_change=first["change_cursor"])
        assert [n["node_id"] for n in delta["nodes"]] == ["leaf5"]
        detail = svc.get_task_summary("batch", node_id="leaf5")
        assert detail["node"]["planner_guidance"] == "Check boundary conditions"
        assert detail["node"]["statement"] == "True"
        full = svc.get_task_overview("batch")
        sizes = [len(json.dumps(value).encode()) for value in (full, first, delta)]
        print("JSON bytes for overview, first summary and delta", sizes)
        assert sizes[0] > sizes[1] > sizes[2]
        with db.transaction() as conn:
            conn.execute("UPDATE nodes SET status='PRUNED' WHERE node_id='leaf5'")
            conn.execute("""INSERT INTO negative_cache(node_id,version,failure_class,strategy_fingerprint,
                tried_approach,lean_error_digest,verifiable_fact,recommended_action,model_family,compiler_fact,
                compiler_digest) VALUES('leaf2',1,'OTHER','','','','','','','','')""")
            conn.execute("INSERT INTO nodes(node_id,task_id,statement,imports) VALUES('new','batch','True','[]')")
        page = svc.get_task_summary("batch", limit=1, since_change=delta["change_cursor"])
        assert page["has_more"] and page["nodes"][0]["status"] == "PRUNED"
        rest = svc.get_task_summary("batch", since_change=page["change_cursor"])
        assert [(n["node_id"], n["failure_count"]) for n in rest["nodes"]] == [("leaf2", 1), ("new", 0)]
