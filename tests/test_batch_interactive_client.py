from pathlib import Path
import subprocess
from proofmesh import client_setup


def test_interactive_prover_has_no_background_configuration(monkeypatch, tmp_path):
    monkeypatch.setattr(client_setup,'select',lambda *a,**kw:'codex')
    monkeypatch.setattr(client_setup.shutil,'which',lambda name:'/usr/bin/codex')
    config=client_setup.settings('interactive_prover')
    assert config['role']=='prover' and config['interactive']
    assert 'model' not in config and 'slots' not in config
    config['exe']='/usr/bin/codex'
    calls=[]
    monkeypatch.setattr(client_setup,'register_service',lambda directory: (_ for _ in ()).throw(AssertionError('service')))
    monkeypatch.setattr(client_setup.subprocess,'run',lambda args,**kw:calls.append(args))
    client_setup.register(tmp_path,config)
    assert calls and calls[0][1:3]==['mcp','add']


def test_native_probe_reports_failure_then_falls_back(monkeypatch,tmp_path,capsys):
    (tmp_path/'lean-toolchain').write_text('leanprover/lean4:v4.36.0')
    monkeypatch.setattr(client_setup.sys,'platform','linux')
    monkeypatch.setattr(client_setup.shutil,'which',lambda name,**kwargs:'/bin/bwrap')
    monkeypatch.setattr(client_setup,'find_lake_in_dir',lambda directory:True)
    monkeypatch.setenv('PROOFMESH_LEAN_BIN',str(tmp_path/'old'))
    monkeypatch.setattr(client_setup,'load_verifier_config',lambda:{})
    monkeypatch.setattr(client_setup,'discover_local_verifier_env',lambda:{'lean_bin':None})
    calls=[]
    def run(args,**kwargs):
        calls.append(kwargs)
        return subprocess.CompletedProcess(args,124 if len(calls)==1 else 0,'','sandbox timeout')
    monkeypatch.setattr(client_setup.subprocess,'run',run)
    assert client_setup.native_lean_bin(tmp_path)
    out=capsys.readouterr().out
    assert 'rc=124' in out and 'sandbox timeout' in out and '探测通过' in out
    assert calls[0]['capture_output'] and calls[0]['timeout']==35


def test_probe_skips_rejected_mount_and_decodes_invalid_stderr(monkeypatch, tmp_path, capsys):
    from proofmesh import verifier
    (tmp_path / 'lean-toolchain').write_text('leanprover/lean4:v4.36.0')
    monkeypatch.setattr(client_setup.sys, 'platform', 'linux')
    monkeypatch.setattr(client_setup.shutil, 'which', lambda name: '/bin/bwrap')
    monkeypatch.setattr(client_setup, 'find_lake_in_dir', lambda directory: True)
    monkeypatch.setenv('PROOFMESH_LEAN_BIN', str(tmp_path / 'rejected'))
    monkeypatch.setattr(client_setup, 'load_verifier_config', lambda: {'lean_bin': str(tmp_path / 'bad')})
    monkeypatch.setattr(client_setup, 'discover_local_verifier_env', lambda: {'lean_bin': None})

    def command(_, *, lean_bin, **kwargs):
        if lean_bin.name == 'rejected':
            raise ValueError('refusing mount')
        return [str(lean_bin)]

    def run(argv, *, errors, **kwargs):
        failed = '.elan' in Path(argv[0]).parts
        return subprocess.CompletedProcess(argv, int(failed), '', bytes([255]).decode('utf-8', errors))

    monkeypatch.setattr(verifier, 'build_l1_bwrap_command', command)
    monkeypatch.setattr(client_setup.subprocess, 'run', run)
    assert client_setup.native_lean_bin(tmp_path) == str(tmp_path / 'bad')
    assert 'rc=1' in capsys.readouterr().out
