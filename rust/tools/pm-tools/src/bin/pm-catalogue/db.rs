use super::{graph, mirrors, Options, Plan, Result, Task};
use sqlx::{types::Json, Connection, PgConnection};

async fn snapshot(conn: &mut PgConnection, options: &Options) -> Result<Plan> {
    let rows=sqlx::query_scalar::<_,Json<Task>>(r#"
        WITH tree AS (
          SELECT task_id, count(*) AS nodes,
                 jsonb_agg(jsonb_build_array(node_id,version,status) ORDER BY node_id) AS generations,
                 count(*) FILTER(WHERE status='VERIFIED') AS verified,
                 bool_or(status='OPEN' AND parent_node_id IS NULL) AS open_root,
                 bool_or(status IN ('LEASED','VERIFYING','NEEDS_REPLAN','STAGED') OR draft_checkpoint IS NOT NULL) AS busy
          FROM nodes GROUP BY task_id
        ), notes AS (
          SELECT n.task_id, array_agg(n.content ORDER BY n.note_id) AS notes
          FROM task_notes n JOIN tasks t USING(task_id)
          WHERE n.content ILIKE '%parent%' AND (n.author_member=t.owner_planner OR lower(n.author_role)='admin' OR n.authority='authoritative')
          GROUP BY n.task_id
        ), candidates AS (
          SELECT t.task_id,t.module_name,t.status,t.parent_task_id,t.pause_reason,
                 encode(sha256(convert_to(jsonb_build_array(t.frozen_statement,t.imports,
                     t.shared_prelude,t.merge_version,t.parent_node_id,t.owner_planner,
                     tree.generations,notes.notes)::text,'UTF8')),'hex') AS source_sha256,
                 t.dispatch_enabled=1 AS enabled,t.catalogue_archived AS archived,
                 t.tags::jsonb AS tags, coalesce(tree.nodes,0) AS nodes,coalesce(tree.verified,0) AS verified,
                 coalesce(tree.open_root,false) AS open_root,
                 coalesce(tree.busy,false)
                   OR EXISTS(SELECT 1 FROM external_verification_jobs j WHERE j.pending AND j.task_id=t.task_id)
                   OR EXISTS(SELECT 1 FROM replan_proposals r WHERE r.status='PENDING' AND r.task_id=t.task_id)
                   OR EXISTS(SELECT 1 FROM task_merge_retries m WHERE m.task_id=t.task_id)
                   OR EXISTS(SELECT 1 FROM contribution_sessions s WHERE s.ended_at IS NULL AND s.task_id=t.task_id)
                   AS busy,
                 btrim(t.frozen_statement) IN ('RiemannHypothesis','NodeStmt ↔ HB','∀ x, el x ≠ 0') AS suspect,
                 coalesce(notes.notes, ARRAY[]::text[]) AS notes
          FROM tasks t LEFT JOIN tree USING(task_id) LEFT JOIN notes USING(task_id)
        ) SELECT to_jsonb(c) FROM candidates c ORDER BY task_id
    "#).fetch_all(&mut *conn).await?;
    let (tasks, planner_queue) = graph::classify(rows.into_iter().map(|t| t.0).collect(), options)?;
    Ok(Plan {
        tasks,
        planner_queue,
        research: mirrors::audit(conn, options.mirrors).await?,
    })
}

pub(super) async fn run(conn: &mut PgConnection, options: &Options) -> Result<(String, Plan)> {
    let mut tx = conn.begin().await?;
    if options.apply.is_some() {
        // Maintenance window only. Fail immediately rather than queue behind a live writer.
        sqlx::raw_sql("SET LOCAL lock_timeout = '2s';
            LOCK TABLE tasks,task_notes,nodes,external_verification_jobs,replan_proposals,
            task_merge_retries,contribution_sessions,pm_projects,pm_work_items,
            pm_deliveries,pm_work_sources,pm_project_dispatch_guards IN SHARE ROW EXCLUSIVE MODE NOWAIT")
            .execute(&mut *tx).await?;
    } else {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
    }
    let plan = snapshot(&mut tx, options).await?;
    let digest = plan.digest()?;
    if let Some(expected) = &options.apply {
        if expected != &digest {
            return Err("plan changed; no writes. Repeat --dry-run and review again".into());
        }
        apply(&mut tx, &plan).await?;
    }
    tx.commit().await?;
    Ok((digest, plan))
}

async fn apply(conn: &mut PgConnection, plan: &Plan) -> Result<()> {
    let mut ids = Vec::new();
    let mut parents = Vec::new();
    let mut actions = Vec::new();
    for (id, e) in &plan.tasks {
        if e.backfill || e.action != "keep" {
            ids.push(id.as_str());
            parents.push(e.parent.as_deref().filter(|_| e.backfill));
            actions.push(e.action);
        }
    }
    let n = sqlx::query(
        r#"UPDATE tasks t SET
        parent_task_id=coalesce(t.parent_task_id,a.parent_id),
        status=CASE WHEN a.action='archive' THEN 'ARCHIVED' ELSE t.status END,
        catalogue_archived=t.catalogue_archived OR a.action IN ('archive','hide'),
        dispatch_enabled=CASE WHEN a.action='keep' THEN t.dispatch_enabled ELSE 0 END,
        pause_reason=CASE WHEN a.action='pause' THEN 'catalogue_paused' ELSE t.pause_reason END
        FROM unnest($1::text[],$2::text[],$3::text[]) AS a(id,parent_id,action)
        WHERE t.task_id=a.id"#,
    )
    .bind(&ids)
    .bind(parents)
    .bind(actions)
    .execute(&mut *conn)
    .await?;
    if n.rows_affected() != ids.len() as u64 {
        return Err("task count mismatch".into());
    }
    let mut projects = Vec::new();
    let mut work_ids = Vec::new();
    let mut work_projects = Vec::new();
    for r in plan.research.iter().filter(|r| r.archive) {
        if let Some(id) = &r.work_id {
            work_projects.push(r.project_id.as_str());
            work_ids.push(id.as_str());
        } else {
            projects.push(r.project_id.as_str());
        }
    }
    let w=sqlx::query("UPDATE pm_work_items w SET catalogue_archived=true
        FROM unnest($1::text[],$2::text[]) AS a(project_id,work_id)
        WHERE w.project_id=a.project_id AND w.work_id=a.work_id AND w.status='OPEN' AND NOT w.catalogue_archived")
        .bind(work_projects).bind(&work_ids).execute(&mut *conn).await?;
    let p=sqlx::query("UPDATE pm_projects SET catalogue_archived=true WHERE project_id=ANY($1) AND NOT catalogue_archived")
        .bind(&projects).execute(&mut *conn).await?;
    if w.rows_affected() != work_ids.len() as u64 || p.rows_affected() != projects.len() as u64 {
        return Err("research count mismatch".into());
    }
    Ok(())
}
