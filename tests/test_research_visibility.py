"""Regression coverage for #research visibility in tokenless/admin workbenches."""

import shutil
import subprocess
from pathlib import Path

from proofmesh import dashboard


def _find_node():
    found = shutil.which("node")
    if found:
        return found
    bundled = Path(r"C:\Users\euxeuxeux\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\node\bin\node.exe")
    return str(bundled) if bundled.exists() else None


def test_render_research_visible_for_tokenless_host_and_anonymous_admin(tmp_path):
    node = _find_node()
    assert node is not None
    page = dashboard.PAGE
    src = page[page.index("function peerText("):page.index("function taskStatus(")]
    probe = tmp_path / "research_visibility.cjs"
    probe.write_text(
        """
const assert = require('node:assert/strict');
const elements = new Map();
function mkNode(tag = 'div') {
  return {
    tagName: tag.toUpperCase(),
    children: [],
    dataset: {},
    hidden: false,
    textContent: '',
    append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = items; },
  };
}
const el = id => {
  if (!elements.has(id)) elements.set(id, mkNode());
  return elements.get(id);
};
const element = (tag, text) => {
  const n = mkNode(tag);
  if (text !== undefined && text !== null) n.textContent = String(text);
  return n;
};
let allowWorkbench = true;
const canOpenWorkbench = () => allowWorkbench;
""" + src + """
const task = {
  owner_planner: null,
  exploration: {enabled: true, pending_decisions: 0, max_active: 2, drafts_used: 0, draft_limit: 5},
};
// 1. Tokenless Host workbench (role='planner', member_id=null, token='')
renderResearch(task, {role: 'planner', member_id: null}, '/api/tasks/t', true);
assert.equal(el('research').hidden, false);
assert.ok(el('research-summary').textContent.includes('主 Planner 未指定'));

// 2. Anonymous admin token (role='admin', member_id=null)
el('research').dataset.view = '';
renderResearch(task, {role: 'admin', member_id: null}, '/api/tasks/t', true);
assert.equal(el('research').hidden, false);

// 3. Unauthenticated visitor when tokenless workbench is off
allowWorkbench = false;
el('research').dataset.view = '';
renderResearch(task, {role: 'planner', member_id: null}, '/api/tasks/t', false);
assert.equal(el('research').hidden, true);
console.log('OK');
""",
        encoding="utf-8",
    )
    run = subprocess.run([node, str(probe)], capture_output=True, text=True, encoding="utf-8", timeout=30)
    assert run.returncode == 0, run.stderr + run.stdout
    assert run.stdout.strip() == "OK"
