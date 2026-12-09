"""Administrator tab for the shared Host console."""

from .github_view import ADMIN_JS

SIGNIN_NO_CREDENTIAL_NOTE = (
    '<p class="note">当前 Host 未配置任何管理凭据：请通过 --token 或 --host-token-file 配置 Host 令牌，或在令牌名册中配置 admin 身份，'
    "当前 GitHub 管理登录也未启用。loopback 访问不会自动放行；配置凭据并重启后此处即可签入。</p>"
)

PANEL = """
<div id="admin" hidden>
<div class="view-title"><h1>管理员控制台</h1><div class="row">
<small class="note" id="admin-asof"></small><button type="button" id="admin-logout" hidden>退出管理</button></div></div>
<div id="admin-signin"><h2>管理访问</h2>__ADMIN_TOKEN_FORM__<p id="admin-access" role="status">请使用管理员身份登录或连接 Host 令牌。</p>__ADMIN_SIGNIN_NOTE__</div>
<div id="admin-content" hidden>__GITHUB_ADMIN__
<section><h2>全站公告与调度</h2>
<form id="broadcast-form"><label>受众 <select name="audience"><option value="human">成员</option><option value="agent">智能体</option></select></label>
<label><input type="checkbox" name="public">匿名可见</label>
<label>级别 <select name="level"><option>info</option><option>warning</option><option>critical</option></select></label>
<label>动作 <select name="action"><option value="inform">通知</option><option value="pause">暂停接单</option><option value="focus">仅目标题</option><option value="normal">恢复接单</option></select></label>
<label>目标题 <input name="task_id"></label><label>开始 <input type="datetime-local" name="starts_at"></label>
<label>失效 <input type="datetime-local" name="expires_at"></label><label>交接截止 <input type="datetime-local" name="deadline"></label>
<label>正文 <textarea name="body" required maxlength="4096"></textarea></label><button>发布</button></form>
<output id="notice-feedback"></output><p id="schedule-status"></p><div id="notice-history"></div><div id="notice-leases"></div></section>
<div class="kpis" id="admin-metrics"></div>
<section><div class="row heading"><h2>需要关注</h2><a class="section-link" href="#live">查看集群明细</a></div>
<div id="admin-alerts"></div></section>
<section id="admin-pool" hidden><h2>远程验证节点</h2><p id="admin-jobs" class="note"></p>
<div id="admin-builds" class="table-wrap"></div>
<div id="admin-queue" class="table-wrap"></div>
<div id="admin-verifier-capacity" class="table-wrap"></div><div id="admin-workers" class="table-wrap"></div></section>
<section><h2>Goldbach 提交网关</h2><p id="gateway-status"></p><div class="table-wrap" id="gateway-jobs"></div></section>
<section><h2>在线配置</h2><p id="admin-persistence" class="note"></p>
<div class="task-grid" id="admin-controls"></div><output id="admin-feedback" aria-live="polite"></output></section>
<section><h2>无 Planner 自动攻关</h2>
<div id="goldbach-panel"></div><output id="goldbach-feedback" aria-live="polite"></output></section>
<section><details><summary><strong>部署配置与生效值</strong></summary>
<p class="note">连接上限、模型分级和本机编译并发可在上方直接应用。轮换凭据时替换部署者配置的私有令牌文件即可。其他部署改动可在此重载。</p>
<div class="row"><button type="button" id="admin-reload">重载部署配置</button><output id="reload-status"></output></div>
<div class="table-wrap" id="admin-deployment"></div></details></section>
<section><h2>协作管理</h2><div class="row toolbar"><a href="#invite">管理邀请码与成员信任</a>
<a href="#workbench">管理任务策略与节点</a></div>
<details><summary>Worker 和客户端的配置位置</summary>
<p>在 Worker 的 verifier.json 或 verifier-worker 启动参数中设置身份、后端、并发、只验证本人草稿、心跳、长轮询、沙箱及自动升级。成员可在<a href="/join/form#invite">成员接入页</a>复制本机安装命令，再由向导注册客户端。</p></details></section>
</div></div>
"""

SCRIPT = r"""
let noticeRequest;
function broadcastFields(form) {
  const f = form.elements, scheduling = f.action.value !== 'inform';
  if (scheduling) f.audience.value = 'agent';
  f.public.disabled = f.audience.value !== 'human';
  if (f.public.disabled) f.public.checked = false;
  f.task_id.disabled = f.action.value !== 'focus';
  f.task_id.required = !f.task_id.disabled;
  f.deadline.disabled = !['focus','pause'].includes(f.action.value);
}
broadcastFields(el('broadcast-form'));
el('broadcast-form').oninput = event => { noticeRequest = null; broadcastFields(event.currentTarget); };
el('broadcast-form').onsubmit = async event => {
  event.preventDefault();
  const form = event.target, data = Object.fromEntries(new FormData(form));
  data.public = form.elements.public.checked;
  data.task_id ||= null;
  for (const field of ['starts_at','expires_at','deadline'])
    data[field] = data[field] ? new Date(data[field]).getTime()/1000 : null;
  data.request_key = noticeRequest ||= crypto.randomUUID();
  event.submitter.disabled = true;
  try {
    await api('/api/admin/notices', data);
    form.reset();
    broadcastFields(form);
    noticeRequest = null;
    el('notice-feedback').textContent = '已发布';
    showToast('全站公告已发布');
    update();
  } catch (e) { el('notice-feedback').textContent = e.message; }
  finally { event.submitter.disabled = false; }
};
function renderBroadcasts(report) {
  if (!report) return;
  const state = report.schedule;
  el('schedule-status').textContent = '当前调度：' + state.mode + ' · 代次 ' + state.generation + ' ' + (state.task_id || '');
  drawTable('notice-history',['ID','发布者','正文','动作','送达 / 确认','状态'],report.notices.map(n =>
    [n.id,n.publisher,n.body,n.action,n.delivered + ' / ' + n.acknowledged,
     n.revoked_at ? '已撤销' : n.expires_at && n.expires_at <= Date.now()/1000 ? '已过期' :
     n.action !== 'inform' && n.id < state.generation ? '已替代' : n.starts_at > Date.now()/1000 ? '待生效' : n.action === 'inform' ?
     plannerButton('撤销','/api/admin/notices/revoke',() => ({notice_id:n.id})) : n.id === state.generation ? '生效' : '已替代']));
  drawTable('notice-leases',['队列','持租约成员 / Worker','到期时间'],report.leases.map(l =>
    [l.queue,l.holder,new Date(l.expires_at*1000).toLocaleString()]));
}
el('admin-logout').onclick = () => {
  if (githubUsername) return el('github-logout').click();
  el('token').value = '';
  el('auth').requestSubmit();
};
function clearAdminSettings() {
  for (const id of ['github-state','github-requests','github-members','github-legacy','github-feedback','github-audit'])
    el(id)?.replaceChildren();
  el('admin-logout').hidden = true;
  el('admin-content').hidden = true;
  for (const id of ['notice-feedback','notice-history','notice-leases','schedule-status','gateway-status','gateway-jobs','admin-asof','admin-metrics','admin-alerts','admin-controls','admin-deployment','admin-workers','admin-verifier-capacity','admin-jobs','admin-builds','admin-queue','admin-feedback','admin-persistence','goldbach-panel','goldbach-feedback'])
    el(id).replaceChildren();
  el('admin-access').hidden = false;
  el('admin-access').textContent = '请使用管理员身份登录或连接 Host 令牌。';
}
el('admin-reload').onclick = async () => {
  try {
    await api('/api/admin/reload', {});
    el('reload-status').textContent = '已请求，等待当前请求结束';
    showToast('已请求重载部署配置');
  } catch (error) {
    el('reload-status').textContent = error.message;
  }
};
function settingEditor(c) {
  const card = element('article'), form = element('form'), input = element(c.choices ? 'select' : c.json ? 'textarea' : 'input');
  card.dataset.key = c.key;
  const label = element('label', c.label), current = element('small'), save = element('button', '应用');
  input.id = 'setting-' + c.key;
  label.htmlFor = input.id;
  if (!c.choices && !c.json) input.type = c.text ? 'text' : c.boolean ? 'checkbox' : 'number';
  input.required = !c.text && !c.boolean;
  input.min = c.min;
  input.max = c.max;
  input.step = c.integer ? '1' : 'any';
  const reset = element('button', '恢复启动值');
  reset.type = 'button';
  form.append(input, save, reset);
  card.append(label, element('small', c.help), current, form);
  let expected = c.value, dirty = false, busy = false, choiceSignature;
  input.oninput = () => { dirty = true; };
  card.sync = next => {
    const display = value => next.choices?.[value] ?? (c.json ? JSON.stringify(value) : value);
    current.textContent = '当前 ' + display(next.value) + ' · 启动值 ' + display(next.startup);
    if (!dirty && !busy) {
      const signature = JSON.stringify([next.choices, next.disabled_choices]);
      if (next.choices && signature !== choiceSignature) {
        choiceSignature = signature;
        input.replaceChildren(...Object.entries(next.choices).map(([value, title]) => {
          const option = new Option(title, value);
          option.disabled = next.disabled_choices.includes(value);
          return option;
        }));
      }
      if (c.boolean) input.checked = next.value;
      else input.value = c.json ? JSON.stringify(next.value, null, 2) : next.value;
      expected = next.value;
    }
    reset.disabled = busy || !next.overridden;
  };
  async function write(value) {
    if (busy) return;
    busy = input.disabled = save.disabled = reset.disabled = true;
    try {
      await api('/api/admin/settings', {key:c.key, expected, value});
      if (!card.isConnected) return;
      dirty = false;
      el('admin-feedback').textContent = c.label + '已更新。';
      showToast(c.label + '已更新');
    } catch (error) {
      if (!card.isConnected) return;
      // A conflict requires a fresh baseline and an explicit new edit.
      if (error.status === 409) dirty = false;
      el('admin-feedback').textContent = error.message;
    } finally {
      busy = input.disabled = save.disabled = false;
      if (card.isConnected) await update();
    }
  }
  form.onsubmit = event => {
    event.preventDefault();
    try {
      const value = c.json ? JSON.parse(input.value) : c.text ? input.value : c.boolean ? input.checked : input.valueAsNumber;
      if (c.json && (value === null || typeof value !== 'object' || Array.isArray(value))) {
        throw new TypeError('Expected JSON object');
      }
      write(value);
    } catch {
      el('admin-feedback').textContent = '请输入有效的 JSON 对象。';
    }
  };
  reset.onclick = () => write(null);
  return card;
}
function goldbachEditor() {
  const form = element('form'), fields = element('fieldset'), legend = element('legend', 'Goldbach 重点题设置');
  const enabled = element('input'), limit = element('input'), mode = element('select');
  enabled.type = 'checkbox';
  limit.type = 'number'; limit.min = '1'; limit.max = '100'; limit.required = true;
  const labeled = (id, name, input) => {
    const field = element('span'), label = element('label', name + ' ');
    label.htmlFor = input.id = 'goldbach-' + id;
    field.append(label, input);
    return field;
  };
  mode.add(new Option('自动从候选池补位', 'auto'));
  mode.add(new Option('仅攻关手动指定的题目', 'manual'));
  const choices = element('select'), add = element('button', '加入清单'), manual = element('div');
  const ids = element('textarea');
  ids.rows = 4;
  ids.placeholder = '每行一个候选题号，排在前面的优先';
  add.type = 'button';
  manual.append(labeled('candidates', '候选题', choices), add, labeled('ids', '按优先顺序填写题号', ids));
  const save = element('button', '保存攻关设置'), reset = element('button', '恢复网关默认值');
  reset.type = 'button';
  fields.append(legend, labeled('enabled', '启用自动攻关', enabled), labeled('limit', '同时攻关题数', limit),
                labeled('mode', '选题方式', mode), manual, save, reset);
  form.append(fields, element('small', '下一轮网关同步时生效。暂停自动攻关后仍同步主站已证题。'));
  let expected, dirty = false, busy = false, pool = null;
  const poolStatus = element('p', '', 'note');
  form.prepend(poolStatus);
  const selection = () => ids.value.split(/\s+/).filter(Boolean);
  function displayMode() {
    manual.hidden = mode.value !== 'manual';
    ids.required = enabled.checked && !manual.hidden;
  }
  form.oninput = () => { dirty = true; displayMode(); };
  mode.onchange = enabled.onchange = form.oninput;
  add.onclick = () => {
    if (!choices.value) return;
    ids.value = [...new Set([...selection(), choices.value])].join('\n');
    dirty = true;
  };
  form.sync = state => {
    const registered = state.registered;
    const missing = registered ? state.value.task_ids.filter(id => !state.candidates.includes(id)) : [];
    poolStatus.textContent = !registered ? '可提前保存策略，网关首次同步时使用。手动选题请填写 Goldbach 题号。' :
      missing.length ? '清单中尚未登记到网关候选池的题号：' + missing.join('、') : '';
    poolStatus.hidden = !poolStatus.textContent;
    if (JSON.stringify(pool) !== JSON.stringify(state.candidates)) {
      pool = state.candidates;
      choices.replaceChildren(...pool.map(id => new Option(id, id)));
      add.disabled = !pool.length;
    }
    if (!dirty && !busy) {
      expected = state.value;
      enabled.checked = expected.enabled;
      limit.value = expected.focus_limit;
      mode.value = expected.mode;
      ids.value = expected.task_ids.join('\n');
      displayMode();
    }
    fields.disabled = busy || !state.editable;
    reset.disabled = !state.overridden;
  };
  async function write(value) {
    if (busy) return;
    busy = fields.disabled = true;
    try {
      const result = await api('/api/admin/settings', {key:'goldbach_focus', expected, value});
      if (!form.isConnected) return;
      expected = result.value;
      dirty = false;
      el('goldbach-feedback').textContent = '已保存，下次网关同步时生效。';
      showToast('自动攻关设置已保存');
    } catch (error) {
      if (!form.isConnected) return;
      if (error.status === 409) dirty = false;
      el('goldbach-feedback').textContent = error.message;
    } finally {
      busy = fields.disabled = false;
      if (form.isConnected) await update();
    }
  }
  form.onsubmit = event => {
    event.preventDefault();
    write({enabled:enabled.checked, focus_limit:limit.valueAsNumber, mode:mode.value,
           task_ids:selection()});
  };
  reset.onclick = () => write(null);
  return form;
}
function renderAdminSettings(config, live, gateway) {
  el('gateway-status').textContent = gateway ? '最近联系 ' + new Date(gateway.at * 1000).toLocaleString() : '等待网关连接';
  const states = {claiming:'正在认领', claimed:'已认领', submitting:'正在提交', submitted:'主站已收件',
    checking:'主站核验中', kernel_verified:'内核已核验', accepted:'主站已通过', rejected:'主站已拒绝',
    expired:'租约已过期', released:'租约已归还', error:'主站核验出错', blocked:'等待网关处理'};
  drawTable('gateway-jobs', ['题目','提交账号','状态','合并版本','主站回执','诊断'], (gateway?.jobs || []).map(j => {
    let receipt = j.submission_id || '—';
    if (j.published_sha) {
      receipt = element('a', j.published_sha.slice(0, 12));
      receipt.href = 'https://github.com/CGandGameEngineLearner/goldbach-proofs/commit/' + j.published_sha;
    }
    return [j.task, j.account, states[j.state] || j.state, String(j.version || '—'), receipt, j.diagnostic || '—'];
  }));
  el('reload-status').textContent = ({applied:"已载入", pending:"等待当前请求结束", rejected:"载入失败，继续使用原配置"})[config.reload_status] || "";
  const {runtime:r, online, outcomes:o} = live, v = online.verifiers;
  el('admin-logout').hidden = false;
  el('admin-access').hidden = true;
  el('admin-content').hidden = false;
  el('admin-asof').textContent = '更新于 ' + new Date(r.server_time * 1000).toLocaleTimeString();
  const metrics = [
    ['在线节点', online.total_nodes, `Planner ${online.role_counts.planner} · Prover ${online.role_counts.prover} · Verifier ${v.online_workers} · Researcher ${online.role_counts.researcher}`],
    v.verifier_mode === 'remote' ? ['等待验证', v.jobs.QUEUED, '占用槽位 ' + v.busy_slots + ' / ' + v.total_slots] :
      ['本机编译并发', live.local_concurrency, 'Host 配置的最大并发数'],
    ['验证通过率', r.verify_runs_total ? r.verify_pass_rate_pct + '%' : '—', r.verify_runs_passed + ' / ' + r.verify_runs_total + ' 次通过 · ' + v.backend],
    ['活跃任务', o.tasks_active, '已合并 ' + o.tasks_merged + ' / ' + o.tasks_total],
    ['活跃租约', o.leased_nodes, '开放节点 ' + o.open_nodes + ' · 待重拆 ' + o.needs_replan_nodes],
    ['待审批提案', o.pending_replan_proposals, '已采纳拆分 ' + o.accepted_decompositions],
  ];
  el('admin-metrics').replaceChildren(...metrics.map(([name, value, note]) => {
    const card = element('article');
    card.append(element('h3', name), element('strong', value), element('small', note));
    return card;
  }));
  el('admin-alerts').replaceChildren(...(live.alerts.length ? live.alerts.map(renderClusterAlert) :
    [element('p', '当前没有集群告警。', 'note')]));
  el('admin-pool').hidden = !live.workers;
  if (live.workers) {
    el('admin-jobs').textContent = '排队 ' + v.jobs.QUEUED + ' · 已认领 ' + v.jobs.CLAIMED +
      ' · 已完成 ' + v.jobs.DONE + ' · 失败 ' + v.jobs.FAILED + ' · 过期 ' + v.jobs.EXPIRED;
    drawTable('admin-builds', ['模块', '构建状态', '构建节点', '尝试次数', '等待作业', '诊断'],
      (v.build_details || []).map(b => [b.module, b.status, b.assigned_worker, b.attempts, b.waiting_jobs, b.diagnostic]));
    const groups = [['类别', v.queue_metrics.by_class], ['节点', v.queue_metrics.by_worker], ['成员', v.queue_metrics.by_member]];
    drawTable('admin-queue', ['维度', '名称', '等待 P50 (秒)', '等待 P95 (秒)', '过期率', '重试率'],
      groups.flatMap(([group, rows]) => Object.entries(rows).map(([name, m]) =>
        [group, name, m.p50_wait_seconds, m.p95_wait_seconds, (100*m.expired_rate).toFixed(1)+'%', (100*m.retry_rate).toFixed(1)+'%'])));
    const authorization = config.advanced_worker_authorization;
    const columns = ['节点','心跳','信任','占用 / 容量','版本','健康','最近自检','冷静期','操作'];
    const healthLabels = {LEGACY:'旧版',HEALTHY:'健康',SELFCHECK_PENDING:'等待自检',
      SELFCHECK_STALE:'自检过期',SELFCHECK_FAILED:'自检失败',COOLDOWN:'冷静中'};
    const cooldownLabels = {MANUAL:'管理员设置',ENV_FAULT_STREAK:'连续环境故障',
      ENV_FAULT_RATIO:'环境故障比例超限',LEASE_EXPIRY:'租约过期',PRINCIPAL:'同一成员冷静中'};
    if (authorization) columns.push('整题证书权限');
    drawTable('admin-verifier-capacity', ['能力','可派节点','空闲槽位','待办','告警'],
      Object.entries(v.capacity || {}).map(([kind, c]) =>
        [kind, c.workers, c.free_slots, c.queued, c.queued && !c.free_slots ? '容量耗尽' : '']));
    drawTable('admin-workers', columns, live.workers.map(w => {
      const row = [w.worker_id, w.status === 'ONLINE' ? '在线' : '已过期', w.trusted ? '可信' : '草稿',
        w.active_jobs + ' / ' + w.max_concurrency, w.worker_version || '未知'];
      const probe = w.last_selfcheck;
      const checks = probe ? Object.entries(probe.checks).map(([kind, c]) =>
        [kind, c.ok ? '通过' : c.execution_class, c.duration_ms + ' ms', c.lean_version, c.image_id]
          .filter(Boolean).join(' · ')) : [];
      const when = (at) => new Date(at * 1000).toLocaleString();
      const pathHealth = Object.entries(w.capability_health || {}).map(([kind, status]) =>
        kind + ' ' + (healthLabels[status] || status)).join(' / ');
      row.push([healthLabels[w.health_status], pathHealth].filter(Boolean).join(' · ') || '—',
        [probe?.at ? when(probe.at) : '', ...checks, w.probe_pending ? '等待上报' : ''].filter(Boolean).join(' / ') || '—',
        w.cooldown_until ? [cooldownLabels[w.cooldown_reason] || w.cooldown_reason, w.cooldown_note, when(w.cooldown_until)]
          .filter(Boolean).join(' · ') : '—');
      const cooling = w.health_status === 'COOLDOWN' && w.cooldown_reason !== 'PRINCIPAL';
      const cooldown = element('button', cooling ? '解除冷静' : '设置冷静');
      cooldown.type = 'button';
      cooldown.onclick = async () => {
        const seconds = cooling ? null : window.prompt('冷静时长（秒）', '600');
        if (!cooling && seconds === null) return;
        if (!cooling && (!/^\d+$/.test(seconds) || Number(seconds) < 1 || Number(seconds) > 86400)) {
          el('admin-feedback').textContent = '时长必须为 1 至 86400 秒。';
          return;
        }
        const reason = window.prompt('记录操作原因');
        if (reason === null) return;
        cooldown.disabled = true;
        try {
          await api('/api/admin/verifiers/cooldown', {worker_id:w.worker_id,
            duration_seconds:cooling ? null : Number(seconds), reason});
          el('admin-feedback').textContent = w.worker_id + ' 的冷静期已更新。';
        } catch (error) {
          el('admin-feedback').textContent = error.message;
        } finally {
          cooldown.disabled = false;
          await update();
        }
      };
      row.push(cooldown);
      if (!authorization) return row;
      if (!w.member_id) return [...row, '—'];
      const state = w.advanced_admitted ? '高级 · 已准入' : w.advanced_authorized ? '已授权 · 待探针' : '普通';
      const action = element('button', w.advanced_authorized ? '撤销高级权限' : '设为高级');
      action.type = 'button';
      action.onclick = async () => {
        action.disabled = true;
        try {
          await api('/api/admin/settings', {key:'advanced_worker_overrides', member_id:w.member_id,
            worker_id:w.worker_id, expected:w.advanced_authorized, value:!w.advanced_authorized});
          el('admin-feedback').textContent = w.worker_id + ' 的证书权限已更新。';
          showToast(w.worker_id + ' 权限已更新');
        } catch (error) {
          el('admin-feedback').textContent = error.message;
        } finally {
          action.disabled = false;
          await update();
        }
      };
      const cell = element('div', w.member_id + ' · ' + state);
      cell.append(action);
      return [...row, cell];
    }));
  }
  el('admin-persistence').textContent = config.persistent ? '更改立即生效，并在 Host 重启后载入。' :
    '更改仅在本次 Host 运行期间生效。启动时指定 --admin-settings-file 可保存更改。';
  const panel = el('goldbach-panel'), focus = config.goldbach_focus;
  if (focus.error) {
    panel.replaceChildren(element('p', focus.error, 'note'));
  } else {
    let editor = panel.querySelector('form');
    if (!editor) {
      editor = goldbachEditor();
      panel.replaceChildren(editor);
    }
    editor.sync(focus);
  }
  const controls = el('admin-controls');
  const keys = new Set(config.controls.map(setting => setting.key));
  for (const card of Array.from(controls.children)) {
    if (!keys.has(card.dataset.key)) card.remove();
  }
  for (const setting of config.controls) {
    const card = el('setting-' + setting.key)?.closest('article') || controls.appendChild(settingEditor(setting));
    card.sync(setting);
  }
  drawTable('admin-deployment', ['配置项','生效值','修改入口'], config.deployment.map(([label,value,source]) =>
    [label, typeof value === 'boolean' ? (value ? '是' : '否') : value, source]));
}
"""

SCRIPT += ADMIN_JS
