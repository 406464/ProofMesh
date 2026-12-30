//! Keep work IDs and delivery history. Hide only idle, sourced static catalogue copies.
use super::Result;
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, PgConnection};
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Row {
    project_id: String,
    project_archived: bool,
    demo: bool,
    work_id: Option<String>,
    work_archived: Option<bool>,
    status: Option<String>,
    mirror: bool,
    protected: bool,
    copies: i64,
    source_sha256: String,
}

#[derive(Serialize)]
pub(super) struct Record {
    pub project_id: String,
    pub work_id: Option<String>,
    pub status: String,
    pub category: &'static str,
    pub archive: bool,
    copies: i64,
    protected: bool,
    source_sha256: Option<String>,
}

pub(super) async fn audit(conn: &mut PgConnection, enabled: bool) -> Result<Vec<Record>> {
    let rows = sqlx::query_scalar::<_,Json<Row>>(
        r#"WITH candidates AS (
            SELECT p.project_id, p.catalogue_archived AS project_archived,
                   encode(sha256(convert_to(jsonb_build_array(w.title,w.spec,w.version,
                       w.lease_epoch,w.source_delivery_id,p.visibility)::text,'UTF8')),'hex') AS source_sha256,
                   (p.project_id='research-demo-20261222' AND p.visibility='private') AS demo,
                   w.work_id, w.catalogue_archived AS work_archived, w.status,
                   coalesce(w.work_id LIKE 'L-%' AND w.spec->>'task_id'=w.work_id
                     AND w.title='Goldbach gap ' || w.work_id
                     AND w.spec ?& ARRAY['catalogue_revision','problem','module_name','frozen_statement','imports','points']
                     AND w.source_delivery_id IS NULL, false) AS mirror,
                   coalesce(w.status!='OPEN' OR w.lease_epoch>0 OR w.version<>1
                     OR EXISTS (SELECT 1 FROM pm_deliveries d WHERE (d.project_id,d.work_id)=(w.project_id,w.work_id))
                     OR EXISTS (SELECT 1 FROM pm_work_sources s WHERE (s.project_id,s.work_id)=(w.project_id,w.work_id))
                     OR EXISTS (SELECT 1 FROM pm_project_dispatch_guards g WHERE (g.project_id,g.work_id)=(w.project_id,w.work_id) AND g.active),
                     false) AS protected,
                   count(w.work_id) OVER (PARTITION BY w.work_id) AS copies
            FROM pm_projects p LEFT JOIN pm_work_items w USING(project_id)
            WHERE p.project_id IN ('goldbach','erdos','twin-primes','collatz','ben-green','triangle-log-saving','research-demo-20261222')
        ) SELECT to_jsonb(c) FROM candidates c ORDER BY project_id,work_id"#)
        .fetch_all(conn).await?;
    let mut records = Vec::new();
    let mut projects = BTreeMap::new();
    for Json(w) in rows {
        let eligible = (w.mirror || w.demo) && !w.protected;
        let p = projects
            .entry(w.project_id.clone())
            .or_insert((w.project_archived, true));
        p.1 &= !w.protected && (w.work_archived.unwrap_or(w.demo) || eligible);
        if w.work_id.is_some() {
            let archived = w.work_archived == Some(true);
            records.push(Record {
                project_id: w.project_id,
                work_id: w.work_id,
                status: w.status.unwrap_or_default(),
                category: if archived {
                    "hidden"
                } else if w.demo {
                    "demo"
                } else if w.mirror {
                    "mirror"
                } else {
                    "other"
                },
                archive: enabled && eligible && !archived,
                copies: w.copies,
                protected: w.protected,
                source_sha256: Some(w.source_sha256),
            });
        }
    }
    for (id, (archived, safe)) in projects {
        records.push(Record {
            project_id: id,
            work_id: None,
            status: if archived { "hidden" } else { "visible" }.into(),
            category: "project",
            archive: enabled && safe && !archived,
            copies: 0,
            protected: !safe,
            source_sha256: None,
        });
    }
    Ok(records)
}
