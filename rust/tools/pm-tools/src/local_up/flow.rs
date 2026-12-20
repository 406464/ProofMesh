use super::http::call;
use super::util::sha256_hex;
use super::{require, Failure, Options, Result, EXIT_API, EXIT_PREREQ, MANIFEST_VERSION};
use reqwest::{Client, Method};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn demo_manifest(bench: &str) -> Value {
    json!({
        "schema_version": 1,
        "bench_id": bench,
        "display_name": "Local synthetic workbench",
        "version": MANIFEST_VERSION,
        "work_kinds": {
            "sample_task": {"label": "sample_task"},
            "followup_task": {"label": "followup_task"}
        },
        "delivery_kinds": {
            "sample_report": {"auto_accept_on_verify_pass": false}
        }
    })
}

pub(super) fn validate_demo_manifest(bench: &str) -> Result<()> {
    let manifest: pm_domain::projects::BenchManifest = serde_json::from_value(demo_manifest(bench))
        .map_err(|error| Failure::new(EXIT_PREREQ, format!("内置合成清单解析失败：{error}")))?;
    manifest
        .validate_for(bench)
        .map_err(|reason| Failure::new(EXIT_PREREQ, format!("内置合成清单未通过校验：{reason}")))
}

pub(super) async fn run_demo(
    client: &Client,
    base: &str,
    tokens: &BTreeMap<String, String>,
    opts: &Options,
    summary: &mut Value,
) -> Result<()> {
    let project = opts.project.as_str();
    let bench = opts.bench.as_str();
    let manifest = demo_manifest(bench);

    // 1. A host credential without a named member must not act as a project member.
    let denied = call(
        client,
        base,
        tokens,
        "Host",
        Method::POST,
        "",
        Some(&json!({"project_id": project, "title": "Local ProofMesh demo"})),
        403,
    )
    .await?;
    require(
        denied.get("error").and_then(Value::as_str) == Some("named_member_required"),
        format!("Host 凭据应被拒绝：{denied}"),
    )?;
    summary["checks"]["host_token_requires_named_member"] = json!(true);
    eprintln!("[1/9] 身份校验：Host 凭据被拒绝（named_member_required）");

    // 2. Create the project as Plan; members are fixed at creation.
    let created = call(
        client,
        base,
        tokens,
        "Plan",
        Method::POST,
        "",
        Some(&json!({
            "project_id": project,
            "title": "Local ProofMesh demo",
            "members": ["Author", "Ada"],
            "visibility": "private"
        })),
        200,
    )
    .await?;
    require(
        created.get("owner_id").and_then(Value::as_str) == Some("Plan"),
        format!("创建者应成为 owner：{created}"),
    )?;
    require(
        created.get("visibility").and_then(Value::as_str) == Some("private"),
        format!("visibility 应为 private：{created}"),
    )?;
    summary["project"] = created.clone();
    eprintln!("[2/9] 项目 {project} 已创建，owner=Plan，成员=Author,Ada（visibility=private）");

    // 3. Bind the synthetic manifest.
    let bound = call(
        client,
        base,
        tokens,
        "Plan",
        Method::PUT,
        &format!("/{project}/benches/{bench}"),
        Some(&json!({"expected_revision": 0, "enabled": true, "manifest": manifest})),
        200,
    )
    .await?;
    require(
        bound.get("revision").and_then(Value::as_i64) == Some(1),
        format!("首次绑定 revision 应为 1：{bound}"),
    )?;
    require(
        bound.get("manifest_version").and_then(Value::as_str) == Some(MANIFEST_VERSION),
        format!("绑定版本不符：{bound}"),
    )?;
    summary["binding"] = json!({
        "bench_id": bench,
        "revision": bound.get("revision"),
        "manifest_version": bound.get("manifest_version"),
        "enabled": true
    });
    eprintln!("[3/9] 已绑定清单 {bench}@{MANIFEST_VERSION}，revision=1");

    // 4. Create work and claim it as Author.
    call(
        client,
        base,
        tokens,
        "Plan",
        Method::POST,
        &format!("/{project}/work"),
        Some(&json!({
            "work_id": "probe",
            "bench_id": bench,
            "manifest_version": MANIFEST_VERSION,
            "kind": "sample_task",
            "title": "Local synthetic sample",
            "spec": {"rows": [1, 1, 2]}
        })),
        200,
    )
    .await?;
    let lease = call(
        client,
        base,
        tokens,
        "Author",
        Method::POST,
        &format!("/{project}/work/probe/claim"),
        Some(&json!({"work_version": 1, "expected_epoch": 0})),
        200,
    )
    .await?;
    require(
        lease.get("holder_id").and_then(Value::as_str) == Some("Author"),
        format!("租约持有者应为 Author：{lease}"),
    )?;
    require(
        lease.get("lease_epoch").and_then(Value::as_i64) == Some(1),
        format!("lease_epoch 应为 1：{lease}"),
    )?;
    eprintln!(
        "[4/9] 工作 probe 创建，Author 认领成功（lease_epoch={}）",
        lease
            .get("lease_epoch")
            .and_then(Value::as_i64)
            .unwrap_or(-1)
    );

    // 5. Deliver as Author; the same request must replay the same receipt.
    let content = "Local quickstart sample report.\nRows: [1, 1, 2]; distinct values: 2.\n";
    let content_sha256 = sha256_hex(content);
    let config_sha256 = sha256_hex("local-quickstart-config v1\n");
    let submit = json!({
        "work_version": lease["work_version"],
        "lease_epoch": lease["lease_epoch"],
        "request_id": "local-r1",
        "kind": "sample_report",
        "input_fingerprint": format!("sha256:{config_sha256}"),
        "config_sha256": config_sha256,
        "evidence_level": "observation",
        "content": content
    });
    let receipt = call(
        client,
        base,
        tokens,
        "Author",
        Method::POST,
        &format!("/{project}/work/probe/deliveries"),
        Some(&submit),
        200,
    )
    .await?;
    require(
        receipt.get("author_id").and_then(Value::as_str) == Some("Author"),
        format!("作者应为 Author：{receipt}"),
    )?;
    require(
        receipt.get("content_sha256").and_then(Value::as_str) == Some(content_sha256.as_str()),
        format!("content_sha256 不符：{receipt}"),
    )?;
    require(
        receipt.get("version").and_then(Value::as_i64) == Some(1),
        format!("交付版本应为 1：{receipt}"),
    )?;
    let delivery_id = receipt
        .get("delivery_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new(EXIT_API, format!("回执缺少 delivery_id：{receipt}")))?
        .to_string();
    let version = receipt
        .get("version")
        .and_then(Value::as_i64)
        .ok_or_else(|| Failure::new(EXIT_API, format!("回执缺少 version：{receipt}")))?;

    let replay = call(
        client,
        base,
        tokens,
        "Author",
        Method::POST,
        &format!("/{project}/work/probe/deliveries"),
        Some(&submit),
        200,
    )
    .await?;
    require(
        replay == receipt,
        format!("同请求重放应返回同一回执：{replay}"),
    )?;
    summary["checks"]["delivery_replay_identical"] = json!(true);
    eprintln!("[5/9] Author 提交交付 {delivery_id} v{version}，重放回执一致");

    // 6. Self-review is forbidden; read back before review.
    let accept =
        json!({"version": version, "decision": "accepted", "note": "Local quickstart accepted"});
    let self_denied = call(
        client,
        base,
        tokens,
        "Author",
        Method::POST,
        &format!("/{project}/deliveries/{delivery_id}/review"),
        Some(&accept),
        403,
    )
    .await?;
    require(
        self_denied.get("error").and_then(Value::as_str) == Some("self_review_forbidden"),
        format!("自审应被拒绝：{self_denied}"),
    )?;
    summary["checks"]["self_review_forbidden"] = json!(true);
    let pending = call(
        client,
        base,
        tokens,
        "Ada",
        Method::GET,
        &format!("/{project}/deliveries/{delivery_id}"),
        None,
        200,
    )
    .await?;
    require(
        pending.get("review_status").and_then(Value::as_str) == Some("pending"),
        format!("复核前应为 pending：{pending}"),
    )?;
    require(
        pending.get("version").and_then(Value::as_i64) == Some(version),
        format!("交付版本不符：{pending}"),
    )?;
    require(
        pending.get("content").and_then(Value::as_str) == Some(content),
        "交付正文回读不一致",
    )?;
    eprintln!("[6/9] 自审被拒绝；Ada 读回交付正文，状态 pending");

    // 7. Non-author review by Plan.
    let accepted = call(
        client,
        base,
        tokens,
        "Plan",
        Method::POST,
        &format!("/{project}/deliveries/{delivery_id}/review"),
        Some(&accept),
        200,
    )
    .await?;
    require(
        accepted.get("review_status").and_then(Value::as_str) == Some("accepted"),
        format!("复核应为 accepted：{accepted}"),
    )?;
    require(
        accepted.get("reviewer_id").and_then(Value::as_str) == Some("Plan"),
        format!("复核者应为 Plan：{accepted}"),
    )?;
    eprintln!("[7/9] 非作者成员 Plan 复核通过（accepted）");

    // 8. Reference the accepted delivery from a new work item.
    let followup = json!({
        "work_id": "followup",
        "bench_id": bench,
        "manifest_version": MANIFEST_VERSION,
        "kind": "followup_task",
        "title": "Follow-up from the accepted report",
        "spec": {"rows": [1, 1, 2]},
        "source": {"delivery_id": delivery_id, "version": version}
    });
    let linked = call(
        client,
        base,
        tokens,
        "Plan",
        Method::POST,
        &format!("/{project}/work"),
        Some(&followup),
        200,
    )
    .await?;
    summary["reference_creation"] = linked;
    eprintln!("[8/9] Plan 引用已接受交付创建 followup 工作");

    // 9. Read back through Ada.
    let work = call(
        client,
        base,
        tokens,
        "Ada",
        Method::GET,
        &format!("/{project}/work/followup"),
        None,
        200,
    )
    .await?;
    require(
        work.get("status").and_then(Value::as_str) == Some("OPEN"),
        format!("followup 应为 OPEN：{:?}", work.get("status")),
    )?;
    require(
        work.get("verification_status").and_then(Value::as_str) == Some("unverified"),
        format!(
            "followup 应为 unverified：{:?}",
            work.get("verification_status")
        ),
    )?;
    let source = work.get("source").cloned().unwrap_or(Value::Null);
    require(
        source.get("project_id").and_then(Value::as_str) == Some(project),
        format!("source.project_id 不符：{source}"),
    )?;
    require(
        source.get("work_id").and_then(Value::as_str) == Some("probe"),
        format!("source.work_id 不符：{source}"),
    )?;
    require(
        source.get("delivery_id").and_then(Value::as_str) == Some(delivery_id.as_str()),
        format!("source.delivery_id 不符：{source}"),
    )?;
    require(
        source.get("version").and_then(Value::as_i64) == Some(version),
        format!("source.version 不符：{source}"),
    )?;
    require(
        source.get("content_sha256").and_then(Value::as_str) == Some(content_sha256.as_str()),
        "source.content_sha256 不符",
    )?;
    require(
        source.get("evidence_level").and_then(Value::as_str) == Some("observation"),
        "source.evidence_level 不符",
    )?;
    require(
        source.get("verification_status").and_then(Value::as_str) == Some("unverified"),
        "source.verification_status 应为 unverified",
    )?;
    require(
        source.get("review_status").and_then(Value::as_str) == Some("accepted"),
        "source.review_status 应为 accepted",
    )?;
    require(
        source.get("reviewer_id").and_then(Value::as_str) == Some("Plan"),
        "source.reviewer_id 应为 Plan",
    )?;

    let delivery = call(
        client,
        base,
        tokens,
        "Ada",
        Method::GET,
        &format!("/{project}/deliveries/{delivery_id}"),
        None,
        200,
    )
    .await?;
    require(
        delivery.get("content").and_then(Value::as_str) == Some(content),
        "源交付正文回查不一致",
    )?;
    require(
        delivery.get("review_status").and_then(Value::as_str) == Some("accepted"),
        "源交付复核状态应为 accepted",
    )?;
    require(
        delivery.get("review_note").and_then(Value::as_str) == accept["note"].as_str(),
        "源交付复核说明不一致",
    )?;
    require(
        delivery.get("verification_status").and_then(Value::as_str) == Some("unverified"),
        "源交付应为 unverified",
    )?;
    require(
        delivery.get("evidence_level").and_then(Value::as_str) == Some("observation"),
        "源交付 evidence_level 不符",
    )?;
    require(
        delivery.get("reviewer_id").and_then(Value::as_str) == Some("Plan"),
        "源交付 reviewer_id 应为 Plan",
    )?;

    let probe = call(
        client,
        base,
        tokens,
        "Ada",
        Method::GET,
        &format!("/{project}/work/probe"),
        None,
        200,
    )
    .await?;
    require(
        probe.get("status").and_then(Value::as_str) == Some("ACCEPTED"),
        format!("probe 应为 ACCEPTED：{:?}", probe.get("status")),
    )?;
    let events: Vec<&str> = probe
        .get("events")
        .and_then(Value::as_array)
        .map(|events| {
            events
                .iter()
                .filter_map(|event| event.get("event_kind").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let expected_events = [
        "work.created",
        "work.claimed",
        "delivery.submitted",
        "delivery.accepted",
    ];
    require(
        events == expected_events,
        format!("probe 事件序列不符：{events:?}"),
    )?;
    let claimable = call(
        client,
        base,
        tokens,
        "Ada",
        Method::GET,
        &format!("/{project}/work?claimable=true"),
        None,
        200,
    )
    .await?;
    let claimable_items = claimable
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut claimable_ids: Vec<&str> = claimable_items
        .iter()
        .filter_map(|item| item.get("work_id").and_then(Value::as_str))
        .collect();
    claimable_ids.sort_unstable();
    require(
        claimable_ids == ["followup"],
        format!("可认领列表应只含 followup：{claimable_ids:?}"),
    )?;
    let listed = &claimable_items[0];
    require(
        listed.get("source_delivery_id").and_then(Value::as_str) == Some(delivery_id.as_str()),
        format!("可认领列表的 source_delivery_id 不符：{listed}"),
    )?;
    require(
        listed.get("source_version").and_then(Value::as_i64) == Some(version),
        format!("可认领列表的 source_version 不符：{listed}"),
    )?;
    eprintln!("[9/9] Ada 回查通过：followup OPEN/unverified、源交付正文与复核说明一致、事件链完整");

    let config_sha256_for_summary = config_sha256.clone();
    summary["work"] = json!({
        "work_id": "probe",
        "status": probe.get("status"),
        "events": events,
        "verification_status": probe.get("verification_status")
    });
    summary["delivery"] = json!({
        "delivery_id": delivery_id,
        "version": version,
        "author_id": receipt.get("author_id"),
        "content_sha256": receipt.get("content_sha256"),
        "config_sha256": config_sha256_for_summary,
        "evidence_level": delivery.get("evidence_level"),
        "review_status": delivery.get("review_status"),
        "reviewer_id": delivery.get("reviewer_id"),
        "review_note": delivery.get("review_note"),
        "verification_status": delivery.get("verification_status")
    });
    summary["followup"] = json!({
        "work_id": "followup",
        "kind": "followup_task",
        "status": work.get("status"),
        "verification_status": work.get("verification_status"),
        "source": source,
        "claimable": claimable_ids
    });
    Ok(())
}
