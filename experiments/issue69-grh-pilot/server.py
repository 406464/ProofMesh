import json, sys, time, collections, threading
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from pathlib import Path
from proofmesh.verifier import Verifier
from proofmesh.service import ProofMeshService
from proofmesh.db import ProofMeshDB
from proofmesh.rpc import dispatch
root=Path(__file__).parent
node=json.loads((root/'public-node.json').read_text())
services={}; starts={}; counts=collections.Counter(); locks={}
for arm in ['page','search']:
    v=Verifier('lean',lean_bin=str(Path.home()/'.elan/toolchains/leanprover--lean4---v4.36.0/bin'), project_dir=str(Path.home()/'.cache/pm69-public-pilot-project'), l1_sandbox='bwrap',require_l1_sandbox=True,l1_timeout=90)
    db=ProofMeshDB(':memory:',lease_ttl=420)
    s=ProofMeshService(db,v,tier_overrides={'gpt-6.2-astra':'S'},import_signature_index=root/'index.json')
    s.create_task(node['module'],node['statement'],imports=['Mathlib',*node['imports']],root_node_id='pilotRoot',task_id='pilot')
    services[arm]=s;locks[arm]=threading.Lock()
names={'claim':'claim_node','page':'get_allowed_import_signatures','search':'search_task_imports','draft':'verify_draft','submit':'submit_proof'}
class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        arm=self.path.strip('/')
        if arm not in services:
            self.send_error(404);return
        try:
            inputs=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            tool=inputs['action']; args=inputs['args']
            with locks[arm]:
                now=time.monotonic()
                if arm not in starts:
                    if tool!='claim':raise ValueError('claim first')
                    starts[arm]=now
                if now-starts[arm]>420:raise ValueError('420s wall limit')
                if tool not in ('claim',arm,'draft','submit'):raise ValueError('wrong arm')
                cap={'claim':1,arm:12,'draft':3,'submit':1}[tool]
                if counts[arm,tool]>=cap:raise ValueError('action budget exhausted')
                allowed={'claim':set(),'page':{'offset','module_name'},'search':{'query'},'draft':{'proof_body','helpers'},'submit':{'proof_body','helpers'}}[tool]
                if args.keys()-allowed:raise ValueError('unsupported arguments')
                counts[arm,tool]+=1
                if tool in ('page','search'): args.update(task_id='pilot')
                else:args.update(agent_id='participant',node_id='pilotRoot')
                if tool=='claim':args.update(model_id='gpt-6.2-astra',model_family='gpt',harness='codex',available_minutes=7,max_verify_attempts=3,token_budget=20000)
                if tool=='submit':args.update(submission_id='final',lease_epoch=1)
                msg=dict(jsonrpc='2.0',id=sum(counts[arm,t] for t in names),method='tools/call',params=dict(name=names[tool],arguments=args))
                wall=time.time()
                reply=dispatch(services[arm],msg,member_id='participant',role='prover')
                record=dict(arm=arm,started_unix_s=wall,seconds_since_claim=now-starts[arm],duration_s=time.monotonic()-now,request=msg,response=reply)
                with (root/(arm+'.jsonl')).open('a') as f: f.write(json.dumps(record,ensure_ascii=False)+'\n')
                data=reply.get('result',{}).get('content',[{}])[0].get('text')
                payload=json.loads(data) if data else reply
        except Exception as ex: payload={'error':str(ex)}
        content=json.dumps(payload,ensure_ascii=False).encode();self.send_response(200);self.send_header('Content-Length',str(len(content)));self.end_headers();self.wfile.write(content)
server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
(root/'port').write_text(str(server.server_port))
print('READY',server.server_port,flush=True)
server.serve_forever()
