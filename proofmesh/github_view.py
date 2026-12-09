"""First-party browser surfaces for GitHub enrollment and approval."""
from . import tile_motion

# GitHub mark from Primer Octicons (MIT).
MARK = ('<svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16" fill="currentColor">'
        '<path d="M6.766 11.328c-2.063-.25-3.516-1.734-3.516-3.656 0-.781.281-1.625.75-2.188-.203-.515-.172-1.609.063-2.062.625-.078 1.468.25 1.968.703.594-.187 1.219-.281 1.985-.281.765 0 1.39.094 1.953.265.484-.437 1.344-.765 1.969-.687.218.422.25 1.515.046 2.047.5.593.766 1.39.766 2.203 0 1.922-1.453 3.375-3.547 3.64.531.344.89 1.094.89 1.954v1.625c0 .468.391.734.86.547C13.781 14.359 16 11.53 16 8.03 16 3.61 12.406 0 7.984 0 3.563 0 0 3.61 0 8.031a7.88 7.88 0 0 0 5.172 7.422c.422.156.828-.125.828-.547v-1.25c-.219.094-.5.156-.75.156-1.031 0-1.64-.562-2.078-1.609-.172-.422-.36-.672-.719-.719-.187-.015-.25-.093-.25-.187 0-.188.313-.328.625-.328.453 0 .844.281 1.25.86.313.452.64.655 1.031.655s.641-.14 1-.5c.266-.265.47-.5.657-.656"/></svg>')

PROOFMESH_LOGO = '<svg viewBox="0 0 36 36" width="36" height="36" aria-hidden="true"><path fill="currentColor" d="M0 0h36v36H0z"/><path fill="none" stroke="white" stroke-width="2" d="m7 26 11-18 11 18H7l16-10M12 18l17 8"/><g fill="white"><circle cx="7" cy="26" r="2.5"/><circle cx="18" cy="8" r="2.5"/><circle cx="29" cy="26" r="2.5"/></g></svg>'

ACCOUNT = r"""<!doctype html><html lang="zh" data-theme="light"><head><meta charset="utf-8"><title>个人中心 · ProofMesh</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<script>try{if(document.cookie.split('; ').includes('proofmesh_theme=dark')) document.documentElement.dataset.theme='dark';}catch{}</script>
<style>__TILE_STYLE__
:root{
  color-scheme:dark;
  --page:#121b16;--panel:#1e2a22;--tint:#26342a;--command:#14221b;--command-ink:#f4efdf;
  --field:#16201a;--ink:#f4efdf;--muted:#b4bdae;--line:#3c4d41;--field-border:#566b5d;
  --accent:#e3c580;--accent-dark:#f0d79a;--accent-ink:#121b16;--selected:#2a3b30;--mesh:#20382d;
  --verified:#1e3729;--verified-ink:#a2d6b1;--tasks:#382e18;--tasks-ink:#f2d58a;--error:#3c241d;--error-text:#f1a486;
  --gap:10px;--font-ui:'Segoe UI','Segoe UI Variable','Microsoft YaHei UI','PingFang SC','Noto Sans CJK SC','Noto Sans',system-ui,sans-serif;
  --font-mono:'Cascadia Code','JetBrains Mono',ui-monospace,monospace;
  font:100%/1.5 var(--font-ui);
}
:root[data-theme=light]{
  color-scheme:light;
  --page:#f6f4ed;--panel:#fffdf8;--tint:#ecece1;--command:#14241e;--command-ink:#f4efdf;
  --field:#fffdf8;--ink:#17231e;--muted:#58625a;--line:#dad9cc;--field-border:#58625a;
  --accent:#204136;--accent-dark:#15332a;--accent-ink:#fff;--selected:#e9eae0;--mesh:#14241e;
  --verified:#e8f1ea;--verified-ink:#2e614d;--tasks:#f7efd9;--tasks-ink:#664b13;--error:#faeee4;--error-text:#a73e24;
}
*{box-sizing:border-box}
html,body{overflow-x:clip}
body{margin:0;background:var(--page);color:var(--ink);font-family:var(--font-ui);-webkit-font-smoothing:antialiased}
:focus-visible{outline:2px solid var(--accent);outline-offset:2px}
header{background:var(--panel);border-bottom:1px solid color-mix(in srgb,var(--line) 55%,transparent)}
nav,main{max-width:64rem;margin:auto;padding-inline:clamp(16px,3vw,36px)}
nav{display:flex;flex-wrap:wrap;align-items:center;gap:8px 14px;min-height:62px;padding-block:10px}
nav a:first-child{margin-right:auto;font-weight:600;font-size:1.35rem;letter-spacing:-.025em}
#username{font:600 .875rem/1.3 var(--font-mono);color:var(--muted);min-width:0;max-width:100%;overflow-wrap:anywhere}
#github-logout{white-space:nowrap;flex:none}
main{padding-top:clamp(24px,4vw,44px);padding-bottom:64px}
.return-link{position:relative;display:inline-flex;align-items:center;gap:12px;min-height:40px;margin-bottom:8px;color:var(--ink);font-size:.875rem;font-weight:600;text-decoration:none}
.return-link::before{content:"";width:30px;height:30px;flex:none;border:2px solid var(--ink);border-radius:50%;transition:background-color 110ms ease,border-color 110ms ease}
.return-link::after{content:"";position:absolute;left:13px;top:50%;width:7px;height:7px;border:solid var(--ink);border-width:0 0 2px 2px;transform:translateY(-50%) rotate(45deg);transition:border-color 110ms ease,transform 140ms var(--content-slide-easing)}
@media(hover:hover){.return-link:hover{color:var(--accent-dark)}.return-link:hover::before{background:var(--accent);border-color:var(--accent)}.return-link:hover::after{border-color:var(--accent-ink);transform:translate(-1.5px,-50%) rotate(45deg)}}
h1{font-size:clamp(2.35rem,4.4vw,3.75rem);font-weight:300;line-height:1.08;letter-spacing:-.03em;margin:0 0 22px}
h2{font-size:.8125rem;font-weight:600;letter-spacing:.04em;margin:0;opacity:.88}
a{color:inherit;text-underline-offset:3px}
nav a{text-decoration:none}
.brand{display:inline-flex;align-items:center;gap:10px;color:var(--ink)}.brand svg{width:30px;height:30px;color:var(--mesh)}
#tiles{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--gap);perspective:1400px}
.tile{display:flex;flex-direction:column;gap:8px;padding:clamp(18px,2.2vw,26px);background:var(--panel);border:0;border-radius:0;min-width:0;min-height:168px;transition:box-shadow 110ms ease,transform 75ms var(--content-slide-easing)}
#profile{grid-column:1/-1;min-height:0;flex-direction:row;gap:22px;align-items:center;background:var(--mesh);color:var(--command-ink)}
#profile > div:not(.avatar){min-width:0;flex:1}
.avatar{position:relative;display:grid;place-items:center;width:5rem;height:5rem;flex:none;background:var(--accent);color:var(--accent-ink);font-size:2.25rem;font-weight:300;border-radius:0}
:root[data-theme=light] .avatar{background:color-mix(in srgb,var(--command-ink) 16%,var(--mesh));color:var(--command-ink)}
.avatar img{position:absolute;inset:0;width:100%;height:100%;object-fit:cover}
#login{font-size:clamp(1.5rem,2.6vw,2.15rem);font-weight:300;letter-spacing:-.02em;opacity:1;line-height:1.15;overflow-wrap:anywhere}
dl{display:flex;flex-wrap:wrap;gap:10px 28px;margin:10px 0 0}
dt{font-size:.72rem;font-weight:600;letter-spacing:.05em;opacity:.72}
dd{margin:2px 0 0;font-family:var(--font-mono);font-size:.875rem;overflow-wrap:anywhere}
small{color:var(--muted);font-size:.8rem}
.metric{display:block;font-size:clamp(2.5rem,3.8vw,3.75rem);font-weight:300;line-height:1.02;letter-spacing:-.04em;font-variant-numeric:tabular-nums;margin-top:6px}
#solved{background:var(--verified);color:var(--verified-ink)}
#solved small{color:inherit;opacity:.8}
#active{background:var(--panel);color:var(--ink);border-top:3px solid var(--accent)}
#online{text-align:left;background:var(--tasks);color:var(--tasks-ink);border:0;cursor:pointer;align-items:stretch;justify-content:space-between;font-family:var(--font-ui)}
#online > b{font-size:.8125rem;font-weight:600;letter-spacing:.04em;opacity:.88}
#online small{display:block;color:inherit;opacity:.82;margin-top:4px}
#online .tile-face{display:flex;flex-direction:column;justify-content:flex-start}
#online .tile-footer{display:inline-flex;align-items:center;gap:7px;font-size:.78rem;font-weight:600;letter-spacing:.03em;margin-top:auto;padding-top:10px;opacity:.9}
#online .tile-footer::after{content:"";width:.42em;height:.42em;border:solid currentColor;border-width:1.5px 1.5px 0 0;transform:rotate(45deg);transition:transform 140ms var(--content-slide-easing)}
@media(hover:hover){#online:hover,#workbench:hover{box-shadow:inset 0 0 0 2px color-mix(in srgb,currentColor 42%,transparent)}#online:hover .tile-footer::after{transform:translateX(3px) rotate(45deg)}#online:hover .tile-track{animation-play-state:paused!important}}
#online:active,#workbench:active,button:not(:disabled):active,.action:active{transform:scale(.982)}
#tiles > section:not(#profile):not(#solved):not(#active):not(#services){background:var(--tint);align-items:flex-start}
#bind{width:100%}
#join{grid-column:1/-1;min-height:0;background:var(--tint);display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px 16px;align-items:end}
#join > h2{grid-column:1/-1}
#join > label{margin:0}
#join > button{grid-column:1/-1;justify-self:start;margin-top:4px}
#binding{margin:4px 0;font-size:.9rem;line-height:1.5}
ul{list-style:none;margin:8px 0 0;padding:8px 0 0;border-top:1px solid color-mix(in srgb,currentColor 20%,transparent);max-height:14rem;overflow:auto;display:grid;gap:4px}
li{overflow-wrap:anywhere;font-family:var(--font-mono);font-size:.82rem}
li a{display:block;padding:3px 0;text-decoration:none}
li a:hover{text-decoration:underline}
#workbench{display:flex;flex-direction:row;align-items:center;justify-content:flex-start;grid-column:1/-1;min-height:0;padding:18px 24px;background:var(--accent);color:var(--accent-ink);font-size:1.05rem;font-weight:600;text-decoration:none;letter-spacing:.01em;transition:background-color 90ms ease,box-shadow 110ms ease,transform 75ms var(--content-slide-easing)}
@media(hover:hover){#workbench:hover{background:var(--accent-dark)}}
#services{grid-column:1/-1;min-height:0;background:var(--panel);border-top:3px solid var(--line)}
#service-list{display:grid;gap:6px;margin-top:8px}
#service-list p{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:10px;margin:0;padding:10px 14px;background:var(--tint);font-family:var(--font-mono);font-size:.85rem}
label{display:flex;flex-direction:column;gap:6px;margin:10px 0;font-size:.8125rem;font-weight:600;color:var(--muted)}
input,select,button,.action{font:inherit;border-radius:0}
input,select{border:2px solid var(--field-border);background:var(--field);color:var(--ink);padding:6px 11px;min-height:38px;width:100%}
select{appearance:none;-webkit-appearance:none;padding-inline-end:32px;background-image:linear-gradient(45deg,transparent 50%,var(--muted) 50%),linear-gradient(135deg,var(--muted) 50%,transparent 50%);background-position:calc(100% - 16px) 50%,calc(100% - 11px) 50%;background-size:5px 5px,5px 5px;background-repeat:no-repeat;cursor:pointer}
input:not([type=checkbox]):not(:disabled):hover,select:not(:disabled):hover{border-color:var(--ink)}
input:not([type=checkbox]):focus,input:not([type=checkbox]):focus-visible,select:focus,select:focus-visible{outline:none}
input:not([type=checkbox]):not(:disabled):focus{border-color:var(--accent)}
select:not(:disabled):open{border-color:var(--accent)}
@supports not selector(:open){select:not(:disabled):focus{border-color:var(--accent)}}
button,.action{display:inline-flex;align-items:center;justify-content:center;gap:8px;min-height:38px;padding:6px 18px;border:2px solid var(--accent);cursor:pointer;background:var(--accent);color:var(--accent-ink);font-size:.875rem;font-weight:600;text-decoration:none;transition:background-color 90ms ease,border-color 90ms ease,transform 65ms var(--content-slide-easing)}
@media(hover:hover){button:not(#online):hover,.action:hover{background:var(--accent-dark);border-color:var(--accent-dark)}}
#github-logout,#service-list button,#devices button,#refresh{background:transparent;color:var(--ink);border:2px solid var(--field-border);min-height:34px;padding:4px 14px;font-size:.8125rem}
@media(hover:hover){#github-logout:hover,#service-list button:hover,#devices button:hover,#refresh:hover{background:var(--selected);border-color:var(--accent);color:var(--accent-dark)}}
#tiles.start-enter .tile-track{animation:none!important}
@media(prefers-reduced-motion:reduce){
  *{animation:none!important;transition:none!important}
  #online .tile-track{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:16px;align-items:start}
  #online .tile-peek{position:static;height:auto;justify-content:flex-start}
  #online:active,#workbench:active,button:active,.action:active{transform:none!important}
}
dialog{width:min(42rem,92vw);max-height:82vh;padding:24px 28px;color:var(--ink);background:var(--panel);border:2px solid var(--line);border-top:4px solid var(--accent);border-radius:0}
dialog h2{font-size:1.45rem;font-weight:300;letter-spacing:-.02em;opacity:1;margin-bottom:10px}
dialog::backdrop{background:rgb(0 0 0 / 62%)}
dialog article{border-top:1px solid var(--line);margin:12px 0;padding-top:12px;overflow-wrap:anywhere}
dialog article b{font-family:var(--font-mono);font-size:.9rem}
dialog article p{margin:4px 0 8px;color:var(--muted);font-size:.85rem}
output{display:block;padding:10px 16px;margin:0 0 14px;background:var(--tint);border-inline-start:4px solid var(--accent);font-size:.875rem}
output:empty{display:none}[hidden]{display:none!important}
.theme-toggle{position:relative;display:inline-flex;align-items:center;justify-content:center;width:36px;height:36px;margin:0;padding:0;color:var(--ink);background:transparent;border:2px solid transparent;cursor:pointer;flex:none;transition:background-color 110ms ease,border-color 110ms ease}
@media(hover:hover){.theme-toggle:hover{background:var(--selected);border-color:var(--field-border)}}
.theme-toggle:has(input:focus-visible){outline:2px solid var(--accent);outline-offset:2px}
.theme-toggle input{position:absolute;opacity:0;inset:0;width:100%;height:100%;margin:0;cursor:pointer}
.sun-and-moon{display:block;width:20px;height:20px;overflow:visible}
.sun-and-moon>:is(.moon,.sun,.sun-beams){transform-origin:center center}
.sun-and-moon>.sun{transition:transform .42s var(--content-slide-easing)}
.sun-and-moon>.sun-beams{transition:transform .42s var(--content-slide-easing),opacity .28s ease}
.sun-and-moon .moon>circle{transition:transform .24s cubic-bezier(0,0,0,1)}
@supports(cx:1){.sun-and-moon .moon>circle{transition:cx .24s cubic-bezier(0,0,0,1)}}
.theme-toggle:has(input:checked) .sun-and-moon>.sun{transform:scale(1.68);transition-duration:.24s}
.theme-toggle:has(input:checked) .sun-and-moon>.sun-beams{transform:rotateZ(-25deg);opacity:0;transition-duration:.14s}
.theme-toggle:has(input:checked) .sun-and-moon .moon>circle{transform:translateX(-7px);transition-delay:.15s;transition-duration:.34s}
@supports(cx:1){.theme-toggle:has(input:checked) .sun-and-moon .moon>circle{transform:none;cx:17}}
#account-dialog[data-tone=danger]{border-top-color:var(--error-text)}
#account-dialog[data-tone=danger] #acct-ok{background:var(--error);border-color:var(--error-text);color:var(--error-text)}
.dlg-actions{display:flex;gap:10px;margin-top:16px}
#acct-cancel{background:transparent;color:var(--ink);border-color:var(--field-border)}
@media(max-width:42rem){
  #tiles,#join{grid-template-columns:1fr;gap:8px}
  #profile{align-items:flex-start}
  .avatar{width:3.5rem;height:3.5rem;font-size:1.5rem}
}
</style></head><body><header><nav><a class="brand" href="/">__PROOFMESH_LOGO__ProofMesh</a><b id="username"></b><button id="github-logout" hidden>登出</button><label class="theme-toggle" for="acct-dark-mode" title="切换暗/亮色模式"><input type="checkbox" id="acct-dark-mode" role="switch" aria-label="暗色模式"><svg class="sun-and-moon" aria-hidden="true" width="20" height="20" viewBox="0 0 24 24"><mask class="moon" id="acct-moon-mask"><rect x="0" y="0" width="100%" height="100%" fill="white"/><circle cx="24" cy="10" r="6" fill="black"/></mask><circle class="sun" cx="12" cy="12" r="6" mask="url(#acct-moon-mask)" fill="currentColor"/><g class="sun-beams" stroke="currentColor" stroke-width="2" stroke-linecap="round"><line x1="12" y1="1" x2="12" y2="3"/><line x1="12" y1="21" x2="12" y2="23"/><line x1="4.22" y1="4.22" x2="5.64" y2="5.64"/><line x1="18.36" y1="18.36" x2="19.78" y2="19.78"/><line x1="1" y1="12" x2="3" y2="12"/><line x1="21" y1="12" x2="23" y2="12"/><line x1="4.22" y1="19.78" x2="5.64" y2="18.36"/><line x1="18.36" y1="5.64" x2="19.78" y2="4.22"/></g></svg></label></nav></header>
<main><a class="return-link" href="/">返回集群概览</a><h1>个人中心</h1><output id="status" role="status"></output>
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
</span></span><span class="tile-footer">查看节点状态</span></button>
<section class="tile"><h2>绑定旧 Token</h2><p id="binding"></p>
<form id="bind" hidden><label>原成员令牌 <input type="password" name="token" required></label><button>申请管理员核准</button></form>
<button id="refresh" hidden>检查绑定状态</button></section>
<form class="tile" id="join" hidden><h2>使用团队邀请加入</h2><label>邀请码 <input type="password" name="code" required></label>
<label>成员 ID <input name="member_id" required></label><label>角色 <select name="role"><option>prover</option>
<option>planner</option><option>verifier</option></select></label><button>加入团队</button></form>
<a class="tile" id="workbench" href="/#workbench" hidden>进入工作台 →</a>
<section class="tile" id="services" hidden><h2>已授权客户端</h2><a href="/join/form#invite">安装或连接客户端</a><p>客户端凭据由安装向导自动签发并保存到本机：绑定后运行安装向导即可接入客户端，过程不会弹出「令牌」窗口，也无需手动复制令牌；已签发的凭据在此查看或撤销。旧版邀请码一次性令牌流程对 GitHub 成员已停用。</p><div id="service-list"></div></section>
</div><a class="action" id="signin" href="start" hidden>使用GitHub登录</a>
<dialog id="devices" aria-labelledby="devices-title"><h2 id="devices-title">我的在线节点</h2>
<p id="device-status" role="status"></p><div id="device-list"></div><form method="dialog"><button>关闭</button></form></dialog>
<dialog id="account-dialog" aria-labelledby="acct-dlg-title"><form method="dialog"><h2 id="acct-dlg-title"></h2>
<p id="acct-dlg-body"></p><div class="dlg-actions"><button type="submit" id="acct-ok" value="ok">确认</button><button type="button" id="acct-cancel">取消</button></div></form></dialog>
</main><script>
const el=id=>document.getElementById(id);
const acctTheme=el('acct-dark-mode');
acctTheme.checked=document.documentElement.dataset.theme==='dark';
acctTheme.onchange=()=>{
  const theme=acctTheme.checked?'dark':'light';
  document.documentElement.dataset.theme=theme;
  try{document.cookie=`proofmesh_theme=${theme}; Path=/; Max-Age=31536000; SameSite=Strict`;}catch{}
};
el('devices').onclick=e=>{if(e.target===el('devices'))el('devices').close();};
function accountConfirm(title,body,label='确认',danger=true){
  const dlg=el('account-dialog'),ok=el('acct-ok'),cancel=el('acct-cancel');
  dlg.dataset.tone=danger?'danger':'accent';
  el('acct-dlg-title').textContent=title;el('acct-dlg-body').textContent=body;ok.textContent=label;
  return new Promise(resolve=>{
    const done=v=>{dlg.oncancel=dlg.onclick=cancel.onclick=dlg.querySelector('form').onsubmit=null;if(dlg.open)dlg.close();resolve(v);};
    cancel.onclick=()=>done(false);
    dlg.oncancel=e=>{e.preventDefault();done(false);};
    dlg.onclick=e=>{if(e.target===dlg)done(false);};
    dlg.querySelector('form').onsubmit=e=>{e.preventDefault();done(true);};
    dlg.showModal();ok.focus();
  });
}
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
        if(!(await accountConfirm('撤销节点访问','撤销 '+a.agent_id+' 的访问？当前会话将失效，正在领取的任务将释放。','撤销访问',true)))return;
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
      button.onclick=async()=>{if(await accountConfirm('撤销设备授权','撤销 '+device.name+' 的授权？','撤销授权',true))submit({revoke_device:device.id});};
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
<h3>待审核绑定申请</h3><div id="github-requests"></div>
<h3>已绑定成员</h3><div id="github-members"></div>
<h3>旧凭据迁移状态</h3><div id="github-legacy"></div>
<details><summary>最近管理操作</summary><div id="github-audit"></div></details>
<div class="row"><button id="github-migrate">开始 30 天旧令牌过渡期</button><output id="github-feedback"></output></div></section>"""

ADMIN_JS = """
function renderGithubTeam(report){
  if (!report || !el('github-team')) return;
  const manage=(title,action,r)=>plannerButton(title,'/api/admin/github',()=>({action,github_id:r.github_id,request_id:r.request_id}));
  el('github-state').textContent=report.deadline?'旧令牌截止 '+new Date(report.deadline*1000).toLocaleString():'旧令牌兼容模式';
  el('github-migrate').disabled=!!report.deadline;
  el('github-migrate').onclick=async()=>{if(!(await metroConfirm('开始旧令牌迁移？','立即停止旧式邀请码兑换，30 天后停用旧成员令牌。',{confirmLabel:'开始迁移',danger:true})))return;
    try{await api('/api/admin/github',{action:'start_migration'});showToast('已启动 30 天迁移过渡期');update();}catch(e){el('github-feedback').textContent=e.message;}};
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
    box.append(primary,verifier,plannerButton('保存角色','/api/admin/github',async()=>{
      const roles=[primary.value,verifier.value].filter(Boolean);
      if(!roles.length){el('github-feedback').textContent='请选择角色或移除成员';return null;}
      if(!(await metroConfirm('保存成员角色','保存 '+r.member_id+' 的角色并停用其旧令牌？',{confirmLabel:'保存角色'})))return null;
      return {action:'roles',github_id:r.github_id,roles};
    }),plannerButton('移除','/api/admin/github',async()=>(await metroConfirm('移除成员','移除成员 '+r.member_id+' 并停用其凭据？',{confirmLabel:'移除成员',danger:true}))?
      {action:'remove',github_id:r.github_id}:null));
    return box;
  }
  drawTable('github-members',['GitHub','数字 ID','成员','角色','操作'],report.members.map(r=>
    [r.login,r.github_id,r.member_id,JSON.parse(r.roles).join(', '),memberActions(r)]));
}
"""
