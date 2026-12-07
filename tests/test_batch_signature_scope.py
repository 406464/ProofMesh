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


def test_pages_preserve_large_records_and_filter_local_metadata(tmp_path):
    path = tmp_path / 'catalog.json'
    rows = [
        {'name': 'TestA', 'type': 'x' * 4300, 'docstring': 'See /home/builder/build.lean'},
        {'name': 'TestB', 'type': 'y' * 4300, 'docstring': r'See C:\builder\build.lean'},
        {'name': 'TestC', 'type': 'True', 'axioms': ['x' * 900] * 30},
        {'name': 'TestD', 'type': 'True'},
    ]
    path.write_text(json.dumps({'revision': 'v1', 'modules': {'Mathlib': rows}}))
    index = SignatureIndex(path)
    for read in (lambda pos: index.page(['Mathlib'], None, 'Mathlib', pos),
                 lambda pos: index.search(['Mathlib'], None, 'Test', offset=pos)):
        seen, offset = [], 0
        while offset is not None:
            page = read(offset)
            assert json_bytes(page) <= PAGE_BYTES and page['signatures']
            seen.extend(page['signatures'])
            offset = page['next_offset']
        assert [row['name'] for row in seen] == [row['name'] for row in rows]
        assert [row['type'] for row in seen[:2]] == [row['type'] for row in rows[:2]]
        assert all('docstring' not in row for row in seen)
        assert seen[2]['type_omitted'] == 'byte_limit'
