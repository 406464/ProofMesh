use super::*;
use pm_domain::LeafDependencyStatement;
use serde_json::json;

// Keep the original assembly::tests names in libtest.
include!("leaf.rs");
include!("glue.rs");
include!("guards.rs");

#[test]
fn v4_deliveries_share_frozen_statement_contract() {
    type Assemble = fn(&str, &str, &Value, &str) -> Result<Option<AssembledLeanLeaf>, DomainError>;
    let spec = json!({"frozen_statement": "theorem goal_parent : True", "imports": ["Init"]});
    for (assemble, kind, delivery) in [
        (
            assemble_v4_lean_delivery as Assemble,
            "leaf_proof",
            json!({"proof_body": "by trivial"}),
        ),
        (
            assemble_v4_glue_delivery,
            "decomposition",
            json!({
                "children": [{"node_id": "c1", "statement": "True"}],
                "glue_proof": "by exact c1"
            }),
        ),
    ] {
        let expected = assemble("w-1", kind, &spec, &delivery.to_string())
            .unwrap()
            .unwrap();

        for echo in [
            json!(""),
            json!("  "),
            json!(null),
            json!("  theorem goal_parent : True -- echoed comment\r\n  "),
        ] {
            let mut content = delivery.clone();
            content["frozen_statement"] = echo;
            assert_eq!(
                assemble("w-1", kind, &spec, &content.to_string()).unwrap(),
                Some(expected.clone())
            );
        }
        for echo in [
            json!("theorem goal_parent : False"),
            json!("/- unterminated"),
        ] {
            let mut content = delivery.clone();
            content["frozen_statement"] = echo;
            assert!(matches!(
                assemble("w-1", kind, &spec, &content.to_string()),
                Err(DomainError::BadRequest(_))
            ));
        }

        let fallback = json!({"statement": "theorem goal_parent : True", "imports": ["Init"]});
        assert_eq!(
            assemble("w-1", kind, &fallback, &delivery.to_string()).unwrap(),
            Some(expected)
        );
        for missing in [
            json!({}),
            json!({"frozen_statement": " ", "statement": "True"}),
        ] {
            assert!(
                assemble("w-1", kind, &missing, &delivery.to_string())
                    .unwrap()
                    .is_none()
            );
        }
    }
}
