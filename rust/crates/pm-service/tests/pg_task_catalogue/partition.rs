use super::*;

#[tokio::test]
async fn partition_filters_before_paging_and_preserves_direct_access() {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };
    sqlx::raw_sql(
        r#"INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,tags)
           VALUES ('L-erdos-p411','Demo','True','[]','lean','["goldbach"]'),
                  ('A','Demo','True','[]','lean','[" Zuochai "]'),
                  ('B','Demo','True','[]','lean','["goldbach-mainline-hole"]'),
                  ('C','Conjectures.Erdos.C','True','[]','lean','[]'),
                  ('D','Demo','True','[]','lean','[]'),
                  ('E','Demo','True','[]','lean','[]'),
                  ('Z','Demo','True','[]','lean','["not-zuochai"]');
           UPDATE tasks SET catalogue_archived=true,dispatch_enabled=0 WHERE task_id='D';
           UPDATE tasks SET status='ARCHIVED',dispatch_enabled=0 WHERE task_id='E';
           INSERT INTO nodes(task_id,node_id,status,statement,imports)
           SELECT task_id,task_id||'-root','OPEN','True','[]' FROM tasks;
           UPDATE tasks SET parent_task_id='L-erdos-p411',parent_node_id='L-erdos-p411-root' WHERE task_id='C';"#,
    ).execute(pool.pool()).await.unwrap();
    assert!(
        sqlx::query("UPDATE tasks SET parent_node_id='B-root' WHERE task_id='C'")
            .execute(pool.pool())
            .await
            .is_err()
    );
    let service = WorkbenchService::new(PgRepositories::new(pool), TierConfig::default());
    let auth = AuthContext {
        member_id: Some("owner".into()),
        primary_role: Some("prover".into()),
        roles: BTreeSet::from(["prover".to_string()]),
        ..Default::default()
    };
    let now = 1_700_000_001.;
    let choices = service.task_switcher(&auth, now).await.unwrap();
    assert_eq!(choices.len(), 2);
    assert_eq!(choices[0]["task_id"], "L-erdos-p411");
    assert_eq!(choices[1]["task_id"], "Z");
    let catalog = |options: &[(&str, &str)]| {
        let mut query = vec![
            ("view".to_string(), "catalog".to_string()),
            ("limit".to_string(), "1".to_string()),
        ];
        query.extend(options.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        pm_domain::CatalogQuery::parse(&query).unwrap()
    };
    let first = service
        .task_catalog(&auth, now, catalog(&[]))
        .await
        .unwrap();
    assert_eq!(first["total"], 2);
    assert_eq!(first["items"][0]["topic"], "erdos");
    let expanded = service
        .task_catalog(&auth, now, catalog(&[("include_internal", "true")]))
        .await
        .unwrap();
    assert_eq!(expanded["total"], 5);
    assert_eq!(expanded["items"][0]["is_internal"], true);
    let archives = service
        .task_catalog(&auth, now, catalog(&[("include_archived", "true")]))
        .await
        .unwrap();
    assert_eq!(archives["total"], 4);
    let legacy = service
        .task_catalog(&auth, now, catalog(&[("status", "ARCHIVED")]))
        .await
        .unwrap();
    assert_eq!(legacy["total"], 1);
    assert_eq!(legacy["items"][0]["task_id"], "E");
    assert_eq!(archives["items"][0]["catalogue_archived"], true);
    let by_topic = service
        .task_catalog(
            &auth,
            now,
            catalog(&[("include_internal", "true"), ("topic", "erdos")]),
        )
        .await
        .unwrap();
    assert_eq!(by_topic["total"], 2);
    assert_eq!(by_topic["items"][0]["parent_task_id"], "L-erdos-p411");
    let full = service
        .list_tasks(
            &auth,
            now,
            TaskQuery::parse([("include_internal", "true"), ("include_archived", "true")]).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(full.len(), 7);
    assert!(service.get_task_overview(&auth, now, "C").await.is_ok());
    cleanup.finish().await;
}
