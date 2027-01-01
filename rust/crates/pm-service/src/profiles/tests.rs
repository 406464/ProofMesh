use super::*;
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Flags(AtomicUsize);

#[async_trait]
impl ProfileRepository for Flags {
    async fn public_profiles(&self, members: &[String]) -> Result<BTreeSet<String>, DataError> {
        assert_eq!(members.len(), 2048);
        if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
            Ok(["ada42".to_string()].into())
        } else {
            Err(DataError::Unavailable("offline".into()))
        }
    }

    async fn read_profile(
        &self,
        _: &str,
        _: Option<&str>,
        _: bool,
    ) -> Result<Option<ProfileRecord>, DataError> {
        panic!("the board must never load individual profiles")
    }

    async fn save_profile(&self, _: &str, _: ProfileUpdate) -> Result<ProfileSettings, DataError> {
        unreachable!()
    }
}

#[tokio::test]
async fn visibility_is_batched_and_failure_hides_links_without_dropping_the_board() {
    let repo = Arc::new(Flags(AtomicUsize::new(0)));
    let svc = ProfileService::new(repo.clone());
    let members: Vec<_> = (0..2048)
        .map(|i| json!({"member":format!("Ada{i}"),"total_score":i,"profile_public":true}))
        .collect();
    let mut board = json!({"members":members});
    for step in 1..=2 {
        svc.mark_public(&mut board).await;
        assert_eq!(repo.0.load(Ordering::Relaxed), step);
        for (i, row) in board["members"].as_array().unwrap().iter().enumerate() {
            assert_eq!(row["profile_public"], step == 1 && i == 42);
            assert_eq!(row["total_score"], i);
        }
    }
}

#[test]
fn public_rank_uses_the_displayed_season_order_without_importing_other_fields() {
    let mut settings = ProfileSettings::private("Ada");
    settings.public = true;
    let data = ProfileRecord {
        settings,
        github_login: Some("not_public@example.invalid".into()),
        roles: vec!["member".into(), "unrecognized-secret".into()],
        work: Default::default(),
    };
    let board = json!({"historical_available":true, "members":[
        {"member":"Bob","total_score":450},
        {"member":"ada","total_score":36.75,"share_pct":1.2,"online":true,
         "tokens":"unrecognized-secret","models":["private"]}
    ]});
    let view = visitor_payload(data, &board, true, 1767225600.);
    assert_eq!(view["metrics"]["rank"], 2);
    assert_eq!(view["metrics"]["total_score"], 36.75);
    assert_eq!(view["metrics"]["share_pct"], 1.2);
    assert_eq!(view["metrics"]["board_label"], "S1 动态积分榜");
    assert_eq!(view["online"], true);
    assert_eq!(view["roles"], json!(["prover"]));
    assert!(view["github_login"].is_null());
    assert!(!view.to_string().contains("unrecognized-secret"));
    assert!(view.get("models").is_none());
}
