"""First-party browser surfaces for GitHub enrollment and approval."""
ACCOUNT = r"""<!doctype html><html lang="zh"><meta charset="utf-8"><title>GitHub 成员登录</title>
<meta name="viewport" content="width=device-width,initial-scale=1"><style>
:root{color-scheme:light dark;font:16px/1.55 system-ui,sans-serif}
main{max-width:38rem;margin:8vh auto;padding:0 1rem}form{margin:1.4rem 0;padding:1rem;border:1px solid #8888;border-radius:.5rem}
label{display:block;margin:.7rem 0}input,select,button{font:inherit;padding:.35rem}
input{box-sizing:border-box;width:100%}button,a{cursor:pointer}output{display:block}
</style><main><header><b id="username"></b> <button id="github-logout" hidden>登出</button></header><h1>连接 ProofMesh 成员身份</h1><p id="who"></p><output id="status" role="status"></output>
<form id="bind" hidden><h2>绑定已有成员</h2><label>原成员令牌 <input type="password" name="token" required></label>
<button>申请管理员核准</button></form>
<form id="join" hidden><h2>使用团队邀请加入</h2><label>邀请码 <input type="password" name="code" required></label>
<label>成员 ID <input name="member_id" required></label><label>角色 <select name="role"><option>prover</option>
<option>planner</option><option>verifier</option></select></label><button>加入团队</button></form>
<button id="refresh">检查绑定状态</button> <a href="start">重新登录 GitHub</a>
</main><script>
const el=id=>document.getElementById(id);
async function submit(data) {
  try {
    const res=await fetch('account',{method:'POST',redirect:'error',headers:{'Content-Type':'application/json'},body:JSON.stringify(data)});
    const r=await res.json();
    if (!res.ok) throw Error(r.error);
    el('username').textContent=r.login;el('github-logout').hidden=false;
    el('who').textContent='GitHub ID '+r.github_id;
    if(r.member_id){
      const target=new URL('../../',location.href);
      location.replace(target.href+'#workbench'); return;
    }
    el('bind').hidden=el('join').hidden=false;
    el('status').textContent=r.pending?'等待管理员核准绑定 '+r.pending:'请选择加入方式';
  } catch(e){el('status').textContent=e.message;}
}
el('github-logout').onclick=async()=>{
  try {
    const r=await fetch('logout',{method:'POST',headers:{'Content-Type':'application/json'},body:'{}'});
    if(!r.ok) throw Error('登出失败');
    location.replace('/');
  } catch(e){el('status').textContent=e.message;}
};
el('bind').onsubmit=e=>{e.preventDefault();const f=e.target;submit({token:f.elements.token.value});f.reset();};
el('join').onsubmit=e=>{e.preventDefault();const f=e.target.elements;
 submit({code:f.code.value,member_id:f.member_id.value,roles:[f.role.value]});};
const invite=sessionStorage.getItem('proofmesh_github_invite');
if(invite){el('join').elements.code.value=invite;sessionStorage.removeItem('proofmesh_github_invite');}
el('refresh').onclick=()=>submit({});submit({});
</script></html>"""

INVITE_HANDLER = """if (el('github-login')) el('github-login').onclick=()=>{
  const code=el('redeem-code').value;
  if(code) sessionStorage.setItem('proofmesh_github_invite',code);
};
if (el('github-logout')) el('github-logout').onclick=async()=>{
  try { await api('/auth/github/logout',{});location.reload(); }
  catch(e){el('message').textContent=e.message;}
};
async function syncGithubLogin(){
  try {
    const res=await fetch('/auth/github/session');
    if(res.ok && ((await res.json()).login || '') !== githubUsername) location.reload();
  } catch { /* Retry when the tab becomes active again. */ }
}
window.addEventListener('focus',syncGithubLogin);
window.addEventListener('pageshow',syncGithubLogin);
"""

ADMIN = """<section id="github-team"><h2>GitHub 成员迁移</h2><p id="github-state"></p>
<div id="github-requests"></div><div id="github-members"></div><div id="github-legacy"></div>
<details><summary>最近管理操作</summary><div id="github-audit"></div></details>
<button id="github-migrate">开始 30 天旧令牌过渡期</button><output id="github-feedback"></output></section>"""

ADMIN_JS = """
function renderGithubTeam(report){
  if (!report || !el('github-team')) return;
  const manage=(title,action,r)=>plannerButton(title,'/api/admin/github',()=>({action,github_id:r.github_id,request_id:r.request_id}));
  el('github-state').textContent=report.deadline?'旧令牌截止 '+new Date(report.deadline*1000).toLocaleString():'旧令牌兼容模式';
  el('github-migrate').disabled=!!report.deadline;
  el('github-migrate').onclick=async()=>{if(!confirm('开始迁移？立即停止旧式邀请码兑换，30 天后停用旧成员令牌。'))return;
    try{await api('/api/admin/github',{action:'start_migration'});update();}catch(e){el('github-feedback').textContent=e.message;}};
  drawTable('github-requests',['GitHub','数字 ID','申请绑定成员','角色','核准','拒绝'],report.requests.map(r=>
    [r.login,r.github_id,r.member_id,JSON.parse(r.roles).join(', '),manage('核准','approve',r),manage('拒绝','reject',r)]));
  drawTable('github-audit',['时间','操作者','操作','GitHub ID','成员'],report.audit.map(r=>
    [new Date(r.at*1000).toLocaleString(),r.actor,r.action,r.github_id,r.member_id]));
  const bindings=new Map(report.members.map(r=>[r.member_id,r]));
  drawTable('github-legacy',['旧凭据','持有人','提示','最近使用','迁移状态'],report.legacy.map(r=>{
    const member=bindings.get(r.member_id);
    const status=r.revoked_at?'已撤销':report.deadline && report.deadline*1000<=Date.now()?'已截止':member?.legacy_blocked?'已停用':member?'已绑定':'待迁移';
    return [r.source,r.member_id||'共享 Host',r.token_hint,r.last_used_at?new Date(r.last_used_at*1000).toLocaleString():'—',status];
  }));
  function memberActions(r){
    const box=element('div'), roles=JSON.parse(r.roles);
    const primary=element('select'), verifier=element('select');
    primary.setAttribute('aria-label','成员角色');verifier.setAttribute('aria-label','验证权限');
    for(const role of ['','prover','planner','admin']) primary.append(new Option(role||'无成员角色',role));
    for(const role of ['','draft_verifier','trusted_verifier']) verifier.append(new Option(role||'无验证权限',role));
    primary.value=roles.find(v=>['prover','planner','admin'].includes(v))||'';
    verifier.value=roles.find(v=>['draft_verifier','trusted_verifier'].includes(v))||'';
    box.append(primary,verifier,plannerButton('保存角色','/api/admin/github',()=>{
      const roles=[primary.value,verifier.value].filter(Boolean);
      if(!roles.length){el('github-feedback').textContent='请选择角色或移除成员';return null;}
      if(!confirm('保存 '+r.member_id+' 的角色并停用其旧令牌？'))return null;
      return {action:'roles',github_id:r.github_id,roles};
    }),plannerButton('移除','/api/admin/github',()=>confirm('移除成员 '+r.member_id+' 并停用其凭据？')?
      {action:'remove',github_id:r.github_id}:null));
    return box;
  }
  drawTable('github-members',['GitHub','数字 ID','成员','角色','操作'],report.members.map(r=>
    [r.login,r.github_id,r.member_id,JSON.parse(r.roles).join(', '),memberActions(r)]));
}
"""
