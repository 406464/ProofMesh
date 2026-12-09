"""Pagination and live-task search contract for the ProofMesh dashboard."""

import shutil
import subprocess

import pytest

from proofmesh import dashboard


def _find_node():
    node = shutil.which("node")
    if not node:
        pytest.skip("Node is required for the dashboard JavaScript test")
    return node


def test_dashboard_exposes_pagination_and_task_search():
    page = dashboard.PAGE
    assert 'id="live-task-search"' in page
    assert "function paginateItems(" in page
    assert "function hidePager(" in page
    assert "pagerAnchorAfter(" in page
    assert 'data-pager-for' in page
    assert ".pager {" in page


def test_dashboard_script_parses_cleanly(tmp_path):
    node = _find_node()
    page = dashboard.render(metacognition=True, remote_verifier=True, github=True)
    script = page.split("<script>", 2)[-1].rsplit("</script>", 1)[0]
    js_path = tmp_path / "dashboard_rendered.js"
    js_path.write_text(script, encoding="utf-8")
    run = subprocess.run([node, "--check", str(js_path)], capture_output=True, text=True, encoding="utf-8", timeout=30)
    assert run.returncode == 0, run.stderr


def test_live_task_search_and_pagination_slice_with_node(tmp_path):
    node = _find_node()

    page = dashboard.PAGE
    render_slice = page[page.index("let needsReplanOnly = false;"):page.index("function navigate(")]
    draw_table_src = page[page.index("function drawTable("):page.index("function feed(")]

    probe = tmp_path / "pagination_probe.cjs"
    probe.write_text(
        """
const assert = require('node:assert/strict');
let lastLive = '';
const snapshotSync = new WeakMap();
const serverNow = () => Date.now() / 1000;
const elements = new Map();
const docNodes = new Map();
function mkNode(tag = 'div') {
  const node = {
    tagName: tag.toUpperCase(),
    children: [],
    rows: [],
    tBodies: [],
    cells: [],
    dataset: {},
    style: {},
    attrs: {},
    hidden: false,
    disabled: false,
    selected: false,
    className: '',
    textContent: '',
    value: '',
    checked: false,
    nextElementSibling: null,
    previousElementSibling: null,
    classList: { add() {}, remove() {}, toggle() {} },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    getAttribute(k) { return this.attrs[k]; },
    append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = items; },
    after(sibling) {
      sibling.previousElementSibling = this;
      this.nextElementSibling = sibling;
    },
    createTHead() {
      const thead = mkNode('thead');
      this.children.push(thead);
      return thead;
    },
    createTBody() {
      const tbody = mkNode('tbody');
      this.tBodies.push(tbody);
      this.children.push(tbody);
      return tbody;
    },
    insertRow() {
      const row = mkNode('tr');
      this.rows.push(row);
      this.children.push(row);
      return row;
    },
    insertCell() {
      const cell = mkNode('td');
      this.cells.push(cell);
      this.children.push(cell);
      return cell;
    },
    querySelector() { return null; },
    querySelectorAll() { return []; },
    contains() { return false; },
    closest() { return null; },
  };
  return node;
}
const el = id => {
  if (!elements.has(id)) {
    const n = mkNode('div');
    n.id = id;
    elements.set(id, n);
  }
  return elements.get(id);
};
const element = (tag, text, cls) => {
  const n = mkNode(tag);
  if (text !== undefined && text !== null) n.textContent = String(text);
  if (cls) n.className = cls;
  return n;
};
function Option(text, value) {
  const n = element('option', text);
  n.value = value === undefined ? text : value;
  return n;
}
const badge = text => element('span', text, 'badge');
const taskStatus = status => status;
const canOpenWorkbench = () => false;
const connected = () => false;
const renderHostStatus = () => {};
const renderNotes = () => {};
const drawClock = () => {};
const feed = () => {};
const scheduleScrollScan = () => {};
globalThis.Node = function Node() {};
globalThis.document = {
  createElement: tag => {
    const n = mkNode(tag);
    return new Proxy(n, {
      set(target, prop, value) {
        target[prop] = value;
        return true;
      },
      get(target, prop) {
        if (prop === 'dataset') {
          return new Proxy(target.dataset, {
            set(d, k, v) {
              d[k] = v;
              if (k === 'pagerFor') docNodes.set(v, target);
              return true;
            }
          });
        }
        const val = target[prop];
        return typeof val === 'function' ? val.bind(target) : val;
      }
    });
  },
  querySelector: sel => {
    const m = /^\\[data-pager-for="([^"]+)"\\]$/.exec(sel);
    return m ? (docNodes.get(m[1]) || null) : null;
  },
};
""" + render_slice + "\n" + draw_table_src + """
const tasks = Array.from({length: 365}, (_, i) => ({
  task_id: 'L-task-' + String(i + 1).padStart(3, '0'),
  module_name: 'Conjectures.Goldbach.Task' + (i + 1),
  owner_planner: i % 2 === 0 ? 'alice' : 'bob',
  status: 'ACTIVE',
  verified_leaves: 0,
  total_leaves: 2,
  needs_replan_nodes: i === 250 ? 1 : 0,
  solvability: {ready: i % 3 === 0},
  solvability_tags: [],
}));
const members = Array.from({length: 144}, (_, i) => ({
  online: i < 5, member: 'user-' + i, total_score: 100 - i, share_pct: 1,
  verified_leaves: 1, accepted_decompositions: 0, assisted_handoffs: 0,
  active_minutes: 10, verify_calls: 1, self_reported_tokens: 1000,
}));
const snapshot = {
  online: {
    total_nodes: 1,
    role_counts: {planner: 0, prover: 1, verifier: 0, researcher: 0},
    planners: {count: 0, members: []},
    provers: {count: 1, members: [{member: 'user-0', model_id: 'gpt-5', model_tier: 'A', leased_nodes: 1}], active_leased_nodes: 1},
    verifiers: {online_workers: 0, total_workers: 0, busy_slots: 0, total_slots: 0, verifier_mode: 'local', backend: 'mock', jobs: {QUEUED: 0}},
  },
  outcomes: {tasks_merged: 0, tasks_total: 365, open_nodes: 365, verified_leaves: 0, accepted_decompositions: 0, verified_lines: 0, assisted_handoffs: 0, useful_replan_triggers: 0},
  runtime: {version: '2.14.0', server_time: 1000, host_started_at: 900, verify_runs_total: 0, verify_runs_passed: 0, verify_pass_rate_pct: 0, total_compile_seconds: 0, total_active_minutes: 0},
  tokens: {self_reported_input: 0, self_reported_output: 0, self_reported_exploration: 0, self_reported_total: 0},
  leaderboards: {members, verifiers: [], models: [], harnesses: [], scoring_formula: 'score'},
  recent_activity: {recent_notes_count: 0, recent_notes: [], recent_completions: [], recent_verifications: []},
  tasks_summary: tasks,
  alerts: [],
  model_tiers_summary: {labels: {A: '强力'}, examples: {A: []}, sources: []},
};
renderLive(snapshot);
assert.equal(el('live-tasks').children.length, 12, 'live-tasks must cap page 1 at 12 cards');
const taskPager = docNodes.get('live-tasks');
assert.ok(taskPager && !taskPager.hidden, 'task pager must be visible for 365 tasks');
assert.equal(taskPager.children[0].textContent, '第 1 / 31 页 · 共 365 项');

// Click next page and last page
const nextBtn = taskPager.children[1].children[2];
nextBtn.onclick();
assert.equal(taskPager.children[0].textContent, '第 2 / 31 页 · 共 365 项');
assert.equal(el('live-tasks').children.length, 12);
const lastBtn = taskPager.children[1].children[3];
lastBtn.onclick();
assert.equal(taskPager.children[0].textContent, '第 31 / 31 页 · 共 365 项');
assert.equal(el('live-tasks').children.length, 5);

const memberTable = el('live-members').children[0];
assert.equal(memberTable.tBodies[0].rows.length, 15, 'live-members must cap page 1 at 15 rows');
const memberPager = docNodes.get('live-members');
assert.ok(memberPager && !memberPager.hidden, 'member pager must be visible for 144 members');
assert.equal(memberPager.children[0].textContent, '第 1 / 10 页 · 共 144 项');

// Verify scroll rail stays immediately after .table-wrap when pager is inserted
const wrap = el('live-members');
const fakeRail = element('div', null, 'scroll-rail');
fakeRail.dataset.railFor = 'live-members';
const fakeHint = element('p', null, 'scroll-hint');
fakeHint.dataset.railFor = 'live-members';
wrap.after(fakeRail);
fakeRail.after(fakeHint);
memberPager.children[1].children[2].onclick();
assert.equal(wrap.nextElementSibling, fakeRail);
assert.equal(fakeHint.nextElementSibling, memberPager);

// Verify filtering resets to matching tasks and hides pager when <= 12 results.
el('live-task-search').value = 'L-task-251';
el('live-task-search').oninput();
assert.equal(el('live-tasks').children.length, 1);
assert.equal(taskPager.hidden, true);
renderLive({...snapshot, tasks_summary: tasks.slice(0, 20)});
el('live-task-search').value = '';
el('live-task-search').oninput();
function selectPageSize(size) {
  const selector = taskPager.children[1].children[4].children[0];
  selector.value = String(size);
  selector.onchange();
}
selectPageSize(24);
assert.equal(taskPager.hidden, false);
assert.equal(el('live-tasks').children.length, 20);
selectPageSize(12);
assert.equal(el('live-tasks').children.length, 12);
console.log('OK');
""",
        encoding="utf-8",
    )
    run = subprocess.run([node, str(probe)], capture_output=True, text=True, encoding="utf-8", timeout=30)
    assert run.returncode == 0, run.stderr + run.stdout
    assert run.stdout.strip() == "OK"
