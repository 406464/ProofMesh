"""Regression coverage for issue #244: task-card click handling on the live board."""

from proofmesh.dashboard import PAGE


def _rule(selector):
    return PAGE.split('\n' + selector + ' {', 1)[1].split('}', 1)[0]


def test_summary_escapes_the_card_wide_click_overlay():
    # .task-actions button::after is the deliberate whole-card click target (inset:0 over the
    # position:relative article). The readiness <summary> lives in the same card and must keep
    # its own stacking position, otherwise pointer clicks land on the overlay and the details
    # panel never toggles.
    overlay = _rule('.task-actions button::after')
    assert 'position: absolute' in overlay
    assert 'inset: 0' in overlay
    summary = _rule('.task-readiness summary')
    assert 'position: relative' in summary
    assert 'z-index: 1' in summary


def test_unauthenticated_task_button_focuses_the_token_field():
    # "登录后查看详情" must guide visitors to the access-token input instead of navigating to
    # a workbench they cannot load; the guard has to run before the hash assignment.
    onclick = PAGE.split('button.onclick = () => {', 1)[1].split('};', 1)[0]
    assert "if (!canOpenWorkbench()) {" in onclick
    assert "el('token')?.focus();" in onclick
    assert onclick.index('canOpenWorkbench') < onclick.index('location.hash')
