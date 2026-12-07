import json
import pytest
from proofmesh.signatures import SignatureIndex, PAGE_BYTES, json_bytes


def test_mathlib_scope_pagination_and_metadata(tmp_path):
    path = tmp_path / 'index.json'
    path.write_text(json.dumps({'revision':'v1','modules': {
        'Mathlib.Data.Nat.Basic': [{'name':f'Nat.test{i}', 'type':'True', 'axioms':[], 'kind':'def'} for i in range(8)],
        'Other.Support': [{'name':'Other.test', 'type':'True'}]}}))
    index = SignatureIndex(path)
    assert len(index.page(['Mathlib'], 'Conjectures.Demo.Test', 'Mathlib.Data.Nat.Basic', 0)['signatures']) == 8
    result = index.search(['Mathlib'], 'Conjectures.Demo.Test', 'test', module_prefix='Mathlib')
    assert len(result['signatures']) == 5 and result['next_offset'] == 5
    assert len(index.search(['Mathlib'], 'Conjectures.Demo.Test', 'test', offset=5)['signatures']) == 3
    with pytest.raises(PermissionError):
        index.search(['Mathlib'], 'Conjectures.Demo.Test', 'test', module_prefix='Other.Support')
    assert index.search([], 'Conjectures.Demo.Test', 'test')['signatures'] == []


def test_search_byte_bound(tmp_path):
    path = tmp_path / 'index.json'
    path.write_text(json.dumps({'revision':'v1','modules': {'Mathlib':[
        {'name':'Nat.test', 'type':'True' * PAGE_BYTES}]}}))
    result = SignatureIndex(path).search(['Mathlib'], 'Conjectures.Demo.Test', 'test')
    assert json_bytes(result) <= PAGE_BYTES
    assert result['signatures'][0]['type_omitted'] == 'byte_limit'
