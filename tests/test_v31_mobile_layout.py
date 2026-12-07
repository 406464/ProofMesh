"""Mobile readability contract for the dashboard (issue #190)."""

from proofmesh import dashboard


def test_text_size_adjust_and_short_columns():
    page = dashboard.PAGE
    assert "-webkit-text-size-adjust: 100%" in page
    assert "text-size-adjust: 100%" in page
    # Short enum columns must not break words like normal/lean on phones.
    assert "#live-workers th:nth-child(4)" in page
    assert ".queue-table th:nth-child(5)" in page
    assert ".runs-table th:nth-child(3)" in page
    assert "white-space: nowrap" in page


def test_tier_badge_and_mobile_alert_action():
    page = dashboard.PAGE
    assert ".badge.tier" in page
    assert "node.classList.add('tier')" in page
    assert "row.classList.add('alert-action')" in page
    assert "#alerts p.alert-action" in page


def test_experience_board_ellipsis_and_titles():
    page = dashboard.PAGE
    assert ".live-note-scope {" in page
    assert "text-overflow: ellipsis" in page
    assert "scope.title = scopeText" in page
    assert "preview.title = n.content" in page


def test_shared_scroll_rail_contract():
    page = dashboard.PAGE
    assert ".scroll-rail" in page
    assert ".table-wrap.rail-active" in page
    assert "wireScrollRail" in page
    assert "ensureScrollWrapId" in page
    assert "rail.setAttribute('aria-controls', wrapId)" in page
    assert "dataset.railFor" in page
    assert "MutationObserver" in page
    assert "aria-orientation" in page
    assert "pointerdown" in page
    assert "左右拖动滑块 / 滑动查看剩余部分" in page


def test_table_markup_has_stable_classes():
    page = dashboard.PAGE
    assert '<table class="queue-table">' in page
    assert '<table class="runs-table">' in page

