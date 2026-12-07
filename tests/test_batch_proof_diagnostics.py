import pytest
from proofmesh.guard import check_lean_source
from proofmesh.merger import obligation, diagnostic_locations


def test_community_import_limit_and_override():
    imports = {f'Conjectures.Demo.Mod{i}' for i in range(33)}
    source = '\n'.join(f'import {name}' for name in sorted(imports)) + '\ntheorem test : True := by trivial'
    assert not check_lean_source(source, allowed_imports=imports).ok
    assert check_lean_source(source, allowed_imports=imports, max_community_imports=33).ok
    with pytest.raises(ValueError):
        check_lean_source(source, max_community_imports=True)


def test_fragment_lines_are_mapped_without_changing_source():
    kwargs = dict(name='Conjectures.Demo.Map', statement='True', imports=['Mathlib'],
                  body='by\n  exact helper', helpers='theorem helper : True := by\n  trivial',
                  shared_prelude='open Nat\n-- shared')
    spans = {}
    source, sig = obligation(**kwargs, source_map=spans)
    assert (source, sig) == obligation(**kwargs)
    lines = source.splitlines()
    for key, first in [('helpers','theorem helper'), ('proof_body','by'), ('shared_prelude','open Nat')]:
        assert lines[spans[key]['start_line'] - 1].lstrip().startswith(first)
    line = spans['proof_body']['start_line'] + 1
    result = diagnostic_locations(f'Main.lean:{line}:5: error: mismatch', spans)
    assert result == [dict(section='proof_body',line=2,column=3,generated_line=line,generated_column=5)]
    assert diagnostic_locations('Main.lean:1:1: error: header', spans) == []
