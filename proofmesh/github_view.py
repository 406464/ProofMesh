"""First-party browser surfaces for GitHub enrollment and approval."""
from . import tile_motion

# GitHub mark from Primer Octicons (MIT).
MARK = ('<svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16" fill="currentColor">'
        '<path d="M6.766 11.328c-2.063-.25-3.516-1.734-3.516-3.656 0-.781.281-1.625.75-2.188-.203-.515-.172-1.609.063-2.062.625-.078 1.468.25 1.968.703.594-.187 1.219-.281 1.985-.281.765 0 1.39.094 1.953.265.484-.437 1.344-.765 1.969-.687.218.422.25 1.515.046 2.047.5.593.766 1.39.766 2.203 0 1.922-1.453 3.375-3.547 3.64.531.344.89 1.094.89 1.954v1.625c0 .468.391.734.86.547C13.781 14.359 16 11.53 16 8.03 16 3.61 12.406 0 7.984 0 3.563 0 0 3.61 0 8.031a7.88 7.88 0 0 0 5.172 7.422c.422.156.828-.125.828-.547v-1.25c-.219.094-.5.156-.75.156-1.031 0-1.64-.562-2.078-1.609-.172-.422-.36-.672-.719-.719-.187-.015-.25-.093-.25-.187 0-.188.313-.328.625-.328.453 0 .844.281 1.25.86.313.452.64.655 1.031.655s.641-.14 1-.5c.266-.265.47-.5.657-.656"/></svg>')

PROOFMESH_LOGO = '<svg viewBox="0 0 36 36" width="36" height="36" aria-hidden="true"><path fill="currentColor" d="M0 0h36v36H0z"/><path fill="none" stroke="white" stroke-width="2" d="m7 26 11-18 11 18H7l16-10M12 18l17 8"/><g fill="white"><circle cx="7" cy="26" r="2.5"/><circle cx="18" cy="8" r="2.5"/><circle cx="29" cy="26" r="2.5"/></g></svg>'

ACCOUNT = r"""<!doctype html><html lang="zh"><head><meta charset="utf-8"><title>个人中心 · ProofMesh</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<script>if(document.cookie.split('; ').includes('proofmesh_theme=light')) document.documentElement.dataset.theme='light';</script>
<style>__TILE_STYLE__
:root{color-scheme:dark;--bg:#101210;--panel:#1a1d1a;--fg:#fff;--line:#525652;--sub:#bbc0bb;font:16px/1.55 system-ui,sans-serif}
:root[data-theme=light]{color-scheme:light;--bg:#f6f7f6;--panel:#fff;--fg:#111;--line:#b6bab6;--sub:#505650}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg)}
header{border-bottom:1px solid var(--line);background:var(--panel)}
nav,main{max-width:58rem;margin:auto;padding:1rem clamp(1rem,4vw,2.5rem)}
nav{display:flex;align-items:center;gap:1rem;min-height:4rem}nav a:first-child{margin-right:auto;font-weight:700}
main{padding-top:clamp(2rem,6vw,4rem)}h1{font-size:clamp(2rem,5vw,3rem);font-weight:500;margin:0 0 1rem}
h2{font-size:1.15rem;margin:0}a{color:inherit}nav a{text-decoration:none}
#tiles{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:.7rem}
.tile{padding:1.35rem;background:var(--panel);border:1px solid var(--line);min-width:0}
#profile{grid-column:1/-1;display:flex;gap:1.4rem;align-items:center}
.avatar{position:relative;display:grid;place-items:center;width:5rem;height:5rem;flex:none;background:#28554c;color:white;font-size:2rem}
.avatar img{position:absolute;inset:0;width:100%;height:100%;object-fit:cover}
#login{font-size:1.6rem;font-weight:600}dl{display:flex;flex-wrap:wrap;gap:.4rem 1.2rem;margin:.3rem 0}
dt,small{color:var(--sub)}dd{margin:0;overflow-wrap:anywhere}
.metric{font-size:2.4rem;font-weight:500;line-height:1.2}
#solved{border-top:4px solid #42a885}#active{border-top:4px solid #599bca}
ul{list-style:none;margin:.7rem 0 0;padding:0;max-height:15rem;overflow:auto}li{padding:.3rem 0;overflow-wrap:anywhere}
.brand{display:inline-flex;align-items:center;gap:.55rem}.brand svg{color:#265c48}
label{display:block;margin:.8rem 0}input,select,button,.action{font:inherit;padding:.4rem .8rem;border:1px solid var(--line);border-radius:0}
input,select{background:var(--bg);color:var(--fg);width:100%}button,.action{display:inline-block;cursor:pointer;background:var(--fg);color:var(--bg);text-decoration:none}
#online{text-align:left;border-top:4px solid #bd9254;color:var(--fg);background:var(--panel);align-self:stretch}
#online strong,#online small{display:block}
#workbench{grid-column:1;justify-self:start}
#online .tile-face{display:flex;flex-direction:column}
#tiles.start-enter .tile-track{animation:none!important}
@media(prefers-reduced-motion:reduce){#online .tile-peek{position:static}}
dialog{width:min(40rem,90vw);max-height:80vh;color:var(--fg);background:var(--bg);border:1px solid var(--line)}
dialog::backdrop{background:#0009}dialog article{border-top:1px solid var(--line);margin:1rem 0;padding-top:1rem;overflow-wrap:anywhere}
output{display:block}output:empty{display:none}[hidden]{display:none!important}
@media(max-width:38rem){#tiles{grid-template-columns:1fr}#profile{align-items:flex-start}.avatar{width:3.5rem;height:3.5rem}}
</style></head><body><header><nav><a class="brand" href="/">__PROOFMESH_LOGO__ProofMesh</a><b id="username"></b><button id="github-logout" hidden>登出</button></nav></header>
<main><h1>个人中心</h1><output id="status" role="status"></output>
<div id="tiles" hidden>
<section class="tile" id="profile"><div class="avatar"><span id="initial" aria-hidden="true"></span><img id="avatar" alt="GitHub 头像" referrerpolicy="no-referrer"></div>
<div><h2 id="login"></h2><dl><div><dt>GitHub ID</dt><dd id="who"></dd></div>
<div><dt>团队成员 ID</dt><dd id="member"></dd></div><div><dt>团队角色</dt><dd id="roles"></dd></div></dl></div></section>
<section class="tile" id="solved"><h2>我解决的</h2><b class="metric"></b><ul></ul><small></small></section>
<section class="tile" id="active"><h2>正在解决</h2><b class="metric"></b><ul></ul><small></small></section>
<button class="tile" id="online" type="button" aria-haspopup="dialog"><b>我的在线节点</b>
<span class="tile-window"><span class="tile-track">
<span class="tile-face"><strong class="metric" id="node-count">—</strong><small>在线节点数</small></span>
<span class="tile-peek"><strong class="metric" id="hour-count">—</strong><small>近一小时解决数</small></span>
</span></span></button>
<section class="tile"><h2>绑定旧 Token</h2><p id="binding"></p>
<form id="bind" hidden><label>原成员令牌 <input type="password" name="token" required></label><button>申请管理员核准</button></form>
<button id="refresh" hidden>检查绑定状态</button></section>
<form class="tile" id="join" hidden><h2>使用团队邀请加入</h2><label>邀请码 <input type="password" name="code" required></label>
<label>成员 ID <input name="member_id" required></label><label>角色 <select name="role"><option>prover</option>
<option>planner</option><option>verifier</option></select></label><button>加入团队</button></form>
<a id="workbench" href="/#workbench" hidden>进入工作台 →</a>
<section class="tile" id="services" hidden><h2>已授权客户端</h2><div id="service-list"></div></section>
</div><a class="action" id="signin" href="start" hidden>使用GitHub登录</a>
<dialog id="devices" aria-labelledby="devices-title"><h2 id="devices-title">我的在线节点</h2>
<p id="device-status" role="status"></p><div id="device-list"></div><form method="dialog"><button>关闭</button></form></dialog>
</main><script>
const el=id=>document.getElementById(id);
function showWork(id, group, empty){
  const tile=el(id), list=tile.querySelector('ul');
  tile.querySelector('.metric').textContent=group.total;
  list.replaceChildren();
  for(const node of group.nodes){
    const item=document.createElement('li'), link=document.createElement('a');
    link.href='/#workbench/'+encodeURIComponent(node.task_id);
    link.textContent=node.task_id+' / '+node.node_id;
    item.append(link);list.append(item);
  }
  tile.querySelector('small').textContent=group.total>group.nodes.length?'显示前 '+group.nodes.length+' 个节点':group.total?'':empty;
}
let stats=null, canManage=false, deviceVersion=0;
function paintTile(){
  el('node-count').textContent=stats?.online_count ?? '—';
  el('hour-count').textContent=stats?.solved_hour ?? '—';
}
function paintDevices(){
  const list=el('device-list');list.replaceChildren();
  for(const a of stats?.agents || []){
    const row=document.createElement('article'), title=document.createElement('b'), info=document.createElement('p');
    title.textContent=a.agent_id;
    const state={working:'工作中',idle:'在线空闲',offline:'离线'}[a.status];
    info.textContent=[state,a.enabled?'已启用':'已停用',a.node_id?'当前任务 '+a.node_id:'',
      a.last_seen_at?'最后心跳 '+new Date(a.last_seen_at*1000).toLocaleString():'尚未连接',
      '近一小时解决 '+a.solved_hour].filter(Boolean).join(' · ');
    row.append(title,info);
    if(a.access_id){
      const button=document.createElement('button');button.textContent='撤销访问';
      button.onclick=async()=>{
        if(!confirm('撤销 '+a.agent_id+' 的访问？当前会话将失效，正在领取的任务将释放。'))return;
        button.disabled=true;
        try{
          const res=await fetch('/api/me/agents/revoke',{method:'POST',headers:{'Content-Type':'application/json'},
            body:JSON.stringify({agent_id:a.agent_id,access_id:a.access_id})});
          if(!res.ok)throw Error((await res.json()).error);
          await loadDevices();
        }catch(e){el('device-status').textContent=e.message;button.disabled=false;}
      };
      row.append(button);
    }
    list.append(row);
  }
}
async function loadDevices(){
  const version=++deviceVersion;
  try{
    const res=await fetch('/api/me/agents?activity=1');
    if(!res.ok)throw Error((await res.json()).error);
    const data=await res.json();
    if(version!==deviceVersion)return;
    stats=data;el('device-status').textContent='';
  }catch(e){
    if(version!==deviceVersion)return;
    stats=null;el('device-status').textContent=e.message;
  }
  paintTile();if(el('devices').open)paintDevices();
}
el('online').onclick=()=>{el('devices').showModal();if(canManage){paintDevices();loadDevices();}};
__TILE_ENTRANCE_SCRIPT__
setInterval(()=>{if(!document.hidden && canManage)loadDevices();},15000);
el('avatar').onerror=()=>{el('avatar').hidden=true;};
async function submit(data) {
  try {
    const res=await fetch('account',{method:'POST',redirect:'error',headers:{'Content-Type':'application/json'},body:JSON.stringify(data)});
    const r=await res.json();
    if (!res.ok) {
      if (!Object.keys(data).length) {
        el('signin').hidden=false;
        for (const id of ['tiles','github-logout','username']) el(id).hidden=true;
      }
      throw Error(r.error);
    }
    el('username').textContent=r.login;el('github-logout').hidden=false;
    if(r.member_id && location.hash==='#welcome'){
      location.replace('/#workbench'); return;
    }
    const opening=el('tiles').hidden;
    el('tiles').hidden=el('username').hidden=false;
    if(opening)playStartEntrance(el('tiles'));
    el('signin').hidden=true;
    el('login').textContent=r.login;
    el('initial').textContent=r.login.slice(0,1).toUpperCase();
    const avatar='https://avatars.githubusercontent.com/u/'+r.github_id+'?s=160';
    if(el('avatar').src!==avatar){el('avatar').hidden=false;el('avatar').src=avatar;}
    showWork('solved',r.work.solved,'暂无已验证节点');
    showWork('active',r.work.active,'暂无有效租约');
    el('services').hidden=!r.devices.length;
    el('service-list').replaceChildren();
    for(const device of r.devices){
      const item=document.createElement('p'), button=document.createElement('button');
      item.textContent=device.name+' · '+device.role+' ';
      button.textContent='撤销设备授权';
      button.onclick=()=>{if(confirm('撤销 '+device.name+' 的授权？'))submit({revoke_device:device.id});};
      item.append(button);el('service-list').append(item);
    }
    el('binding').textContent=r.member_id?'当前 GitHub 身份已绑定成员 '+r.member_id:
      r.pending?'等待管理员核准绑定 '+r.pending:'使用原具名成员令牌申请绑定。';
    el('who').textContent=r.github_id;
    el('member').textContent=r.member_id || (r.pending ? r.pending+'（待审核）' : '尚未绑定');
    el('roles').textContent=r.roles.join('、') || '尚未分配';
    el('workbench').hidden=!r.member_id;
    canManage=Boolean(r.member_id && r.roles.some(role=>['prover','planner','admin'].includes(role)));
    if(canManage)loadDevices();
    else {
      stats={agents:[],online_count:0,solved_hour:0};paintTile();
      el('device-status').textContent='尚无 Prover 节点';
    }
    el('bind').hidden=el('join').hidden=el('refresh').hidden=Boolean(r.member_id);
    if(r.member_id){el('status').textContent='';return;}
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
</script></body></html>""".replace("__PROOFMESH_LOGO__", PROOFMESH_LOGO).replace("__TILE_STYLE__", tile_motion.STYLE).replace("__TILE_ENTRANCE_SCRIPT__", tile_motion.ENTRANCE_SCRIPT)

INVITE_HANDLER = """for(const id of ['github-login','github-join']) {
  const link=el(id);
  if(link) link.onclick=()=>{
    const code=el('redeem-code').value;
    if(code) sessionStorage.setItem('proofmesh_github_invite',code);
  };
}
if (el('github-logout')) el('github-logout').onclick=async()=>{
  try { await api('/auth/github/logout',{});location.reload(); }
  catch(e){el('message').textContent=e.message;}
};
async function syncGithubLogin(){
  try {
    const res=await fetch('/auth/github/session');
    if(res.ok){
      const session=await res.json();
      if((session.login || '') !== githubUsername || session.bound !== githubBound) location.reload();
    }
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
