//! Snapshot and validate the proposed live task graph before dispatch or commit.
use super::{decode_json_vec, CommitDecompositionRequest, DataError};
use crate::repo::planner::replanning::dag::reject_duplicate_ids;
use pm_domain::assembly::{validate_assembly_graph, AssemblyNode};
use pm_domain::reflector::SplitPolicy;
use sqlx::{PgConnection, Row};

pub(crate) async fn split_policy(
    db: &mut PgConnection,
    task: &str,
) -> Result<SplitPolicy, DataError> {
    let raw = sqlx::query_scalar::<_, String>(
        "SELECT value FROM runtime_settings WHERE name IN ('split_policy', $1)
         ORDER BY (name=$1) DESC LIMIT 1",
    )
    .bind(format!("split_policy:{task}"))
    .fetch_optional(db)
    .await?;
    let policy: SplitPolicy = match raw {
        None => SplitPolicy::default(),
        Some(raw) => serde_json::from_str(&raw).map_err(|_| {
            DataError::Conflict(
                "REFLECTOR_POLICY: invalid split policy; contact an administrator".into(),
            )
        })?,
    };
    policy.validate().map_err(DataError::Conflict)?;
    Ok(policy)
}

pub(crate) async fn validate(
    db: &mut PgConnection,
    task_id: &str,
    req: &CommitDecompositionRequest,
    shared: &[String],
    admission: bool,
    inlined_count: usize,
) -> Result<(), DataError> {
    // The caller already holds the task and parent locks at settlement.
    // An existing report freeze survives a pilot change. Manual pauses
    // keep their original reason, so check the ownership chain as well.
    let (backend, frozen): (String, bool) = sqlx::query_as(
        "WITH RECURSIVE owners AS (
            SELECT node_id,parent_node_id,version,status,dispatch_pause_origin
            FROM nodes WHERE task_id=$1 AND node_id=$2 AND dispatch_paused=1
            UNION
            SELECT n.node_id,n.parent_node_id,n.version,n.status,n.dispatch_pause_origin
            FROM owners c JOIN nodes n ON n.node_id=c.parent_node_id AND n.task_id=$1
         )
         SELECT backend, EXISTS(
            SELECT 1 FROM owners o WHERE
              (o.node_id=$2 AND o.dispatch_pause_origin='TAUTOLOGICAL_SPLIT') OR
              (o.status='NEEDS_REPLAN' AND EXISTS (
                SELECT 1 FROM split_risk_incidents i
                WHERE i.parent_node_id=o.node_id AND i.parent_version=o.version
              ))
         ) FROM tasks WHERE task_id=$1",
    )
    .bind(task_id)
    .bind(&req.parent_node_id)
    .fetch_one(&mut *db)
    .await?;
    if frozen {
        return Err(DataError::Conflict(
            "REFLECTOR_PAUSED: split under review; contact a planner".into(),
        ));
    }

    // Admission sees the submitted list, but settlement sees unique edges.
    // Check the original request at both stages, after receipt replay.
    reject_duplicate_ids("shared_child_ids", &req.shared_child_ids).map_err(|_| {
        DataError::Conflict("REFLECTOR_FANOUT: shared_child_ids must be distinct".into())
    })?;
    let switches = crate::repo::split_switches(db, task_id).await?;
    let count = shared.len() + req.children.len() + inlined_count;
    // Mock jobs commit directly, without Lean admission or child inlining.
    // Check their original refinement bounds here, after receipt replay.
    if !switches.topology && (admission || backend == "mock") {
        if req.operation == "submit_refinement" && !(2..=4).contains(&count) {
            return Err(DataError::Conflict(
                "REFLECTOR_FANOUT: a refinement requires 2 to 4 total child hypotheses".into(),
            ));
        }
        if admission && !switches.observe {
            return Ok(());
        }
    }
    let policy = if switches.topology || switches.observe {
        match split_policy(db, task_id).await {
            Ok(policy) => Some(policy),
            Err(DataError::Conflict(reason)) => {
                switches.gate(task_id, "config", Err(reason))?;
                None
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    // The trusted verifier may inline all but one child. Apply the minimum
    // to the original proposal and never to the surviving obligations.
    let mut check = policy.map_or(Ok(()), |p| p.check_fanout(count));
    let phase = if admission { "admission" } else { "settlement" };
    if switches.topology && check.is_err() {
        return switches.gate(task_id, phase, check);
    }
    let rows = sqlx::query(
        "SELECT n.node_id, n.parent_node_id, n.status, n.depends_on, n.statement,
            n.difficulty, n.dispatch_paused,
            ARRAY(SELECT e.child_id FROM node_edges e
                  JOIN nodes c ON c.node_id=e.child_id AND c.task_id=e.task_id
                  WHERE e.task_id=n.task_id AND e.parent_id=n.node_id AND c.status <> 'PRUNED')
                  AS shared_children
         FROM nodes n WHERE n.task_id=$1 AND n.status <> 'PRUNED'",
    )
    .bind(task_id)
    .fetch_all(db)
    .await?;
    let mut edges = Vec::with_capacity(rows.len());
    for row in &rows {
        edges.push((
            decode_json_vec(row.try_get("depends_on")?)?,
            row.try_get::<Vec<String>, _>("shared_children")?,
        ));
    }

    let mut graph = Vec::with_capacity(rows.len() + req.children.len());
    for (row, (depends_on, children)) in rows.iter().zip(&edges) {
        let node_id: &str = row.try_get("node_id")?;
        let mut shared_children: Vec<_> = children.iter().map(String::as_str).collect();
        if node_id == req.parent_node_id {
            if let Some(p) = policy {
                let parent = p.check_parent(
                    row.try_get("difficulty")?,
                    row.try_get::<i32, _>("dispatch_paused")? != 0,
                );
                check = check.and(parent);
            }
            shared_children.extend(shared.iter().map(String::as_str));
        }
        graph.push(AssemblyNode {
            node_id,
            parent_node_id: row.try_get("parent_node_id")?,
            status: row.try_get("status")?,
            depends_on,
            shared_children,
            has_assembly_body: false,
        });
    }
    graph.extend(req.children.iter().map(|child| AssemblyNode {
        node_id: &child.node_id,
        parent_node_id: Some(&req.parent_node_id),
        status: "OPEN",
        depends_on: &child.depends_on,
        shared_children: Vec::new(),
        has_assembly_body: false,
    }));
    if let Err(reason) = validate_assembly_graph(&graph) {
        if admission && !switches.topology {
            // Observation must not introduce a new preflight rejection.
            return switches.gate(task_id, phase, Err("ASSEMBLY: invalid snapshot".into()));
        }
        return Err(DataError::Conflict(reason));
    }
    let children: Vec<_> = shared
        .iter()
        .map(String::as_str)
        .chain(req.children.iter().map(|c| c.node_id.as_str()))
        .collect();
    if let Some(p) = policy {
        check = check.and_then(|_| p.check_depth(&graph, &req.parent_node_id, &children));
    }
    if backend == "lean" {
        let mut statements = std::collections::HashMap::new();
        for row in &rows {
            statements.insert(
                row.try_get::<&str, _>("node_id")?,
                row.try_get::<&str, _>("statement")?,
            );
        }
        for child in &req.children {
            statements.insert(&child.node_id, &child.statement);
        }
        let links = graph.iter().flat_map(|n| {
            n.parent_node_id
                .into_iter()
                .map(move |p| (p, n.node_id))
                .chain(n.shared_children.iter().map(move |&c| (n.node_id, c)))
        });
        if !switches.topology && !admission {
            pm_domain::reflector::check_split_legacy(
                &req.parent_node_id,
                &children,
                &statements,
                links.clone(),
            )
            .map_err(DataError::Conflict)?;
        }
        if policy.is_some() {
            check = check.and_then(|_| {
                pm_domain::reflector::check_split(
                    &req.parent_node_id,
                    &children,
                    &statements,
                    links,
                )
            });
        }
    }
    if policy.is_some() {
        switches.gate(task_id, phase, check)
    } else {
        Ok(())
    }
}
