from pathlib import Path
import json,subprocess,os,sys
root=Path(__file__).parent
gold=Path(os.environ['GOLDBACH_CHECKOUT']).resolve()
pm=Path(os.environ['PROOFMESH_CHECKOUT']).resolve()
revision='bbd5c2092a96ddd0b36931429672063c80b30bd1'
def show(repo, ref, file): return subprocess.check_output(['git','-C',repo,'show',ref+':'+file])
modules=['FiniteFixedNonunitMangoldt','GmSmoothingKernelMellin','GmPrimitiveEulerLoss','GmSmoothedExplicitFormula']
(root/'Conjectures/Goldbach').mkdir(parents=True,exist_ok=True)
for m in modules:
 file='Conjectures/Goldbach/'+m+'.lean'
 (root/file).write_bytes(show(gold,revision,'lean/'+file))
rows=json.loads(show(gold,revision,'research/gaps.json'))['gaps']
node=next(v for v in rows if v['module'].endswith('.GmUnsmoothPsiAp'))
(root/'public-node.json').write_text(json.dumps({k:node[k] for k in ('id','module','statement','imports','program')},ensure_ascii=False))
(root/'export_signatures.lean').write_bytes(show(pm,'fca4a88602e1d09d40b7db5e493efd736246898c','proofmesh/export_signatures.lean'))
cmd=['bwrap','--unshare-all','--die-with-parent','--ro-bind','/usr','/usr','--symlink','usr/lib64','/lib64','--symlink','usr/lib','/lib','--proc','/proc','--dev','/dev','--tmpfs','/tmp','--ro-bind',str(Path.home()/'.elan/toolchains/leanprover--lean4---v4.36.0'),'/toolchain','--bind',str(root),'/lab','--chdir','/lab']
paths=['/lab']
manifest=json.loads(show(gold,revision,'lean/lake-manifest.json'))
for p in manifest['packages']:
 path=gold/'lean/.lake/packages'/p['name']
 sha=subprocess.check_output(['git','-C',path,'rev-parse','HEAD'],text=True).strip()
 assert sha==p['rev'],(p['name'],sha,p['rev'])
 lib=path/'.lake/build/lib/lean'
 if lib.exists():
  dest='/libs/'+p['name']
  cmd+=['--ro-bind',str(lib),dest]
  paths.append(dest)
cmd+=['--clearenv','--setenv','PATH','/toolchain/bin:/usr/bin','--setenv','HOME','/tmp','--setenv','LEAN_PATH',':'.join(paths),'/toolchain/bin/lean']
for m in modules:
 base='Conjectures/Goldbach/'+m
 print('compile',m,flush=True)
 subprocess.run(cmd+['-o',base+'.olean',base+'.lean'],check=True,timeout=600)
with (root/'index.json').open('wb') as out:
 subprocess.run(cmd+['--run','export_signatures.lean',revision,*node['imports']],stdout=out,check=True,timeout=100)
print({m:len(x) for m,x in json.loads((root/'index.json').read_text())['modules'].items()})
