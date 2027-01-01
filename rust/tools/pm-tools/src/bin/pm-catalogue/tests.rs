use super::*;
use graph::classify;
use sqlx::Executor;

fn shell(id: &str, module: &str) -> Task {
    Task {
        task_id: id.into(),
        module_name: module.into(),
        status: "ACTIVE".into(),
        tags: vec!["zuochai".into()],
        nodes: 1,
        open_root: true,
        ..Default::default()
    }
}

#[test]
fn parse_fails_closed() {
    assert!(Options::parse(std::iter::empty()).unwrap().apply.is_none());
    for args in [
        vec!["--dry-run", "--apply", "x"],
        vec!["--archive-hole", "L-1"],
        vec!["--apply"],
        vec!["--yes"],
    ] {
        assert!(Options::parse(args.into_iter().map(str::to_string)).is_err());
    }
}

#[test]
fn graph_is_bottom_up_and_ignores_untrusted_unmarked_tasks() {
    let root = shell("L-1", "Foo");
    let mut one = shell("task_a", "FooH02");
    one.tags = vec![" ZUOCHAI ".into()];
    one.notes.push("parent gold: L-1".into());
    let two = shell("task_b", "FooH02Z01_2");
    let mut leaf = shell("task_c", "FooH02Z01_2Z04");
    leaf.notes
        .push("parent PM task: task_b, parent gold: L-1".into());
    leaf.status = "PREFLIGHT_PASSED".into();
    leaf.verified = 1;
    leaf.open_root = false;
    let mut other = one.clone();
    other.task_id = "task_unrelated".into();
    other.module_name = "Other".into();
    other.tags.clear();
    let mut options = Options {
        backfill: true,
        ..Default::default()
    };
    let v = vec![root, one, two, leaf, other];
    let (entries, queue) = classify(v.clone(), &options).unwrap();
    assert_eq!(queue, ["task_b", "task_a"]);
    assert_eq!(entries["task_c"].parent.as_deref(), Some("task_b"));
    assert_eq!(entries["task_b"].evidence, "module");
    assert!(entries["task_a"].backfill);
    assert!(!entries["task_unrelated"].backfill);
    options.archive_holes.insert("task_a".into());
    assert!(classify(v, &options).is_err());
}

#[test]
fn archived_middle_requires_an_idle_retired_subtree() {
    for (leaf_archived, middle_busy, expected) in [
        (false, false, "keep"),
        (true, true, "keep"),
        (true, false, "archive"),
    ] {
        let mut root = shell("L-1", "Foo");
        root.pause_reason = Some("catalogue_paused".into());
        let mut middle = shell("task_middle", "FooH01");
        middle.parent_task_id = Some(root.task_id.clone());
        middle.archived = true;
        middle.busy = middle_busy;
        let mut leaf = shell("task_leaf", "FooH01Z01");
        leaf.parent_task_id = Some(middle.task_id.clone());
        leaf.enabled = !leaf_archived;
        if leaf_archived {
            leaf.status = "ARCHIVED".into();
        }
        let (entries, _) = classify(vec![root, middle, leaf], &Options::default()).unwrap();
        assert_eq!(entries["L-1"].action, expected);
        assert_eq!(entries["task_middle"].action, "keep");
    }
}

#[test]
fn inconsistent_gold_root_or_missing_middle_prevents_backfill() {
    let mut b = shell("task_b", "FooH01Z02");
    b.notes
        .push("parent PM task: task_a, parent gold: L-2".into());
    let mut c = shell("task_c", "FooH01Z99Z01");
    c.notes.push("parent gold: L-1".into());
    let v = vec![
        shell("L-1", "Foo"),
        shell("L-2", "Bar"),
        shell("task_a", "FooH01"),
        b,
        c,
        shell("task_d", "FooH01Z02Z01"),
    ];
    let (entries, queue) = classify(
        v,
        &Options {
            backfill: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(entries["task_b"].evidence, "root_conflict");
    assert_eq!(entries["task_c"].evidence, "orphan");
    for id in ["task_b", "task_c", "task_d"] {
        assert!(!entries[id].backfill);
    }
    assert!(queue.is_empty());
}

#[test]
fn broken_links_and_cycles_remain_untouched() {
    let mut tasks = Vec::new();
    for (id, parent) in [("a", "b"), ("b", "a"), ("c", "a"), ("d", "missing")] {
        let mut t = shell(&format!("task_{id}"), id);
        t.notes.push(format!("parent PM task = task_{parent}"));
        tasks.push(t);
    }
    tasks.push(shell("task_e", "aZ01"));
    tasks.push(shell("task_f", "a"));
    let mut g = shell("task_g", "g");
    g.notes
        .push("parent PM task: task_b\nparent PM task: task_c".into());
    tasks.push(g);
    let (entries, queue) = classify(
        tasks,
        &Options {
            backfill: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(entries["task_a"].category, "cycle_or_descendant");
    assert_eq!(entries["task_c"].category, "cycle_or_descendant");
    assert_eq!(entries["task_e"].evidence, "ambiguous");
    assert_eq!(entries["task_g"].evidence, "ambiguous");
    assert_eq!(entries["task_d"].evidence, "missing");
    assert!(entries.values().all(|e| !e.backfill && e.action == "keep"));
    assert!(queue.is_empty());
}

#[test]
fn review_required_for_stalled_holes_no_subject_based_verdicts() {
    let mut t = shell("task_h", "Hole");
    t.suspect = true;
    let (entries, _) = classify(vec![t.clone()], &Default::default()).unwrap();
    assert_eq!(entries["task_h"].action, "keep");
    let options = Options {
        archive_holes: BTreeSet::from(["task_h".to_string()]),
        ..Default::default()
    };
    let (entries, _) = classify(vec![t.clone()], &options).unwrap();
    assert_eq!(entries["task_h"].action, "archive");
    t.enabled = true;
    assert!(classify(vec![t], &options).is_err());
}

#[test]
fn reviewed_leaf_hidden_only_after_its_structured_parent_passes() {
    let mut parent = shell("L-1", "Foo");
    let mut child = shell("task_child", "FooH01");
    child.status = "PREFLIGHT_PASSED".into();
    child.verified = 1;
    child.parent_task_id = Some("L-1".into());
    let options = Options {
        archive_holes: BTreeSet::from(["task_child".into()]),
        ..Default::default()
    };
    assert!(classify(vec![parent.clone(), child.clone()], &options).is_err());
    parent.status = "MERGED".into();
    parent.verified = 1;
    let (entries, _) = classify(vec![parent, child], &options).unwrap();
    assert_eq!(entries["task_child"].action, "hide");
}

#[test]
fn sensitive_notes_not_in_reports_and_csv_quoted() {
    let mut t = shell("=foo,\"", "Hole");
    t.notes.push("sensitive body".into());
    let (tasks, planner_queue) = classify(vec![t], &Default::default()).unwrap();
    let p = Plan {
        tasks,
        planner_queue,
        research: vec![],
    };
    assert!(!serde_json::to_string(&p).unwrap().contains("sensitive"));
    assert!(p.csv("test").contains("\"'=foo,\"\"\""));
}

#[test]
fn long_chain_does_not_use_recursion() {
    let mut all = vec![shell("L-1", "Root")];
    for i in 0..13168 {
        let mut t = shell(&format!("task_{i}"), &format!("Module{i}"));
        t.parent_task_id = Some(if i == 0 {
            "L-1".into()
        } else {
            format!("task_{}", i - 1)
        });
        all.push(t);
    }
    let (entries, _) = classify(all, &Options::default()).unwrap();
    assert_eq!(entries["L-1"].height, 13168);
}

// Connection-local tables only, including in CI. The explicit search path prevents
// any fallback to persistent tables even in a partially migrated database.
#[tokio::test]
async fn postgres_dry_run_recheck_apply_and_repeat() -> Result<()> {
    let Ok(url) = std::env::var("PROOFMESH_DATABASE_URL") else {
        if std::env::var_os("PROOFMESH_REQUIRE_PG_TEST").is_some() {
            return Err("PostgreSQL required".into());
        }
        eprintln!("set PROOFMESH_DATABASE_URL for the isolated catalogue regression");
        return Ok(());
    };
    let mut c = PgConnection::connect(&url).await?;
    c.execute(include_str!("fixture.sql")).await?;
    let opts = Options {
        backfill: true,
        mirrors: true,
        ..Default::default()
    };
    let (digest, plan) = db::run(&mut c, &opts).await?;
    assert_eq!(plan.tasks["task_locked"].action, "keep");
    assert_eq!(plan.tasks["task_staged"].action, "keep");
    assert_eq!(plan.tasks["task_history"].action, "hide");
    assert_eq!(plan.tasks["L-erdos-p787"].action, "pause");
    assert_eq!(plan.planner_queue, ["task_middle"]);
    assert_eq!(plan.research.iter().filter(|r| r.archive).count(), 2);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from tasks where catalogue_archived")
            .fetch_one(&mut c)
            .await?,
        0
    );
    let apply = Options {
        apply: Some(digest),
        ..opts
    };
    for (change, restore) in [
        (
            "UPDATE tasks SET frozen_statement='Q' WHERE task_id='task_retire'",
            "UPDATE tasks SET frozen_statement='P' WHERE task_id='task_retire'",
        ),
        (
            "UPDATE nodes SET version=2 WHERE task_id='task_retire'",
            "UPDATE nodes SET version=1 WHERE task_id='task_retire'",
        ),
        (
            "UPDATE task_notes SET content='parent PM task: task_middle (edited)' WHERE note_id=1",
            "UPDATE task_notes SET content='parent PM task: task_middle' WHERE note_id=1",
        ),
    ] {
        c.execute(change).await?;
        assert!(db::run(&mut c, &apply)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("plan changed"));
        c.execute(restore).await?;
    }
    c.execute("UPDATE nodes SET status='LEASED' WHERE task_id='task_retire'")
        .await?;
    assert!(db::run(&mut c, &apply).await.is_err());
    c.execute("UPDATE nodes SET status='OPEN' WHERE task_id='task_retire'")
        .await?;
    c.execute(
        "ALTER TABLE pm_work_items ADD CONSTRAINT block_apply CHECK (NOT catalogue_archived)",
    )
    .await?;
    assert!(db::run(&mut c, &apply).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from tasks where catalogue_archived")
            .fetch_one(&mut c)
            .await?,
        0
    );
    c.execute("ALTER TABLE pm_work_items DROP CONSTRAINT block_apply")
        .await?;
    db::run(&mut c, &apply).await?;
    assert!(sqlx::query_scalar::<_,bool>("SELECT
         (SELECT status='PREFLIGHT_PASSED' AND catalogue_archived FROM tasks WHERE task_id='task_history')
         AND (SELECT status='MERGE_FAILED' AND dispatch_enabled=0 AND pause_reason='catalogue_paused' FROM tasks WHERE task_id='L-erdos-p787')
         AND (SELECT status='ARCHIVED' AND dispatch_enabled=0 FROM tasks WHERE task_id='task_retire')
         AND (SELECT parent_task_id='task_middle' FROM tasks WHERE task_id='task_done')
         AND (SELECT sum(compile_ms)=40 FROM contribution_sessions)
         AND (SELECT count(*)=2 FROM nodes WHERE status='VERIFIED')
         AND (SELECT NOT catalogue_archived FROM pm_projects WHERE project_id='goldbach')
         AND (SELECT NOT catalogue_archived FROM pm_work_items WHERE status='LEASED')
         AND (SELECT catalogue_archived FROM pm_work_items WHERE status='OPEN')").fetch_one(&mut c).await?);
    let again = Options {
        apply: None,
        ..apply
    };
    let (_, plan) = db::run(&mut c, &again).await?;
    assert!(plan
        .tasks
        .values()
        .all(|e| e.action == "keep" && !e.backfill));
    assert!(plan.research.iter().all(|w| !w.archive));
    Ok(())
}
