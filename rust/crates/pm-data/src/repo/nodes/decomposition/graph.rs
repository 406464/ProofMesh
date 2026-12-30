//! Snapshot and validate the proposed live task graph before dispatch or commit.
use super::{decode_json_vec, CommitDecompositionRequest, DataError};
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
    // Admission uses a read-only snapshot. At settlement, lock the task
    // after locking the nodes in canonical order and re-read its live DAG.
    let backend = sqlx::query_scalar::<_, String>(if admission {
        "SELECT backend FROM tasks WHERE task_id=$1"
    } else {
        "SELECT backend FROM tasks WHERE task_id=$1 FOR UPDATE"
    })
    .bind(task_id)
    .fetch_one(&mut *db)
    .await?;

    let policy = split_policy(db, task_id).await?;
    // The trusted verifier may inline all but one child. Apply the minimum
    // to the original proposal and never to the surviving obligations.
    policy
        .check_fanout(shared.len() + req.children.len() + inlined_count)
        .map_err(DataError::Conflict)?;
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
            policy
                .check_parent(
                    row.try_get("difficulty")?,
                    row.try_get::<i32, _>("dispatch_paused")? != 0,
                )
                .map_err(DataError::Conflict)?;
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
    validate_assembly_graph(&graph).map_err(DataError::Conflict)?;
    let children: Vec<_> = shared
        .iter()
        .map(String::as_str)
        .chain(req.children.iter().map(|c| c.node_id.as_str()))
        .collect();
    policy
        .check_depth(&graph, &req.parent_node_id, &children)
        .map_err(DataError::Conflict)?;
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
        pm_domain::reflector::check_split(&req.parent_node_id, &children, &statements, links)
            .map_err(DataError::Conflict)?;
    }
    Ok(())
}
