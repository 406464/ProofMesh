//! PG16 storage for member-owned profiles. Only node references are saved.
//! A reassignment or a replan must immediately change what visitors may read.
use crate::{DataError, PgRepositories};
use async_trait::async_trait;
use pm_domain::profiles::{FeaturedNode, ProfileContributions, ProfileSettings, ProfileUpdate};
use sqlx::{postgres::PgRow, types::Json, Postgres, Row, Transaction};
use std::collections::BTreeSet;

// The workbench allows task reads for authenticated non-verifier roles. Only
// completed native nodes are achievements. Never join project deliveries,
// pending proposals, active leases, draft source or archived tasks.
macro_rules! accepted_node {
    () => {
        "n.contributor IS NOT NULL AND split_part(n.contributor, ':', 1) = $1
         AND n.status IN ('VERIFIED','DECOMPOSED')
         AND t.status IN ('ACTIVE','MERGED','PREFLIGHT_PASSED','MERGE_FAILED','NEEDS_REPLAN')"
    };
}

// Bind a linked profile to the original GitHub account. Static members can
// publish without GitHub, but a later binding cannot inherit that opt-in.
macro_rules! active_profile {
    () => {
        "p.github_id IS NOT DISTINCT FROM g.github_id
         AND (g.github_id IS NULL OR (
            jsonb_typeof(pm_json_extract_jsonb(g.roles,'$'))='array'
            AND pm_json_extract_jsonb(g.roles,'$') <> '[]'::jsonb))"
    };
}

mod contributions;

pub struct ProfileRecord {
    pub settings: ProfileSettings,
    pub github_login: Option<String>,
    pub roles: Vec<String>,
    pub work: ProfileContributions,
}

#[async_trait]
pub trait ProfileRepository: Send + Sync {
    async fn read_profile(
        &self,
        member: &str,
        viewer: Option<&str>,
        include_work: bool,
    ) -> Result<Option<ProfileRecord>, DataError>;

    async fn save_profile(
        &self,
        member: &str,
        update: ProfileUpdate,
    ) -> Result<ProfileSettings, DataError>;

    /// Keys are ASCII-folded, as on the public board. No per-row lookups.
    async fn public_profiles(&self, members: &[String]) -> Result<BTreeSet<String>, DataError>;
}

const READ_PROFILE: &str = concat!(
    "SELECT p.member_id, p.display_name, p.bio, p.profile_public, p.show_rank,
            p.show_trend, p.featured_nodes, p.updated_at, g.login, g.roles
     FROM contributor_profiles p
     LEFT JOIN github_members g ON lower(g.member_id) = lower(p.member_id)
     WHERE lower(p.member_id) = lower($1)
        AND (p.profile_public OR p.member_id = $2) AND ",
    active_profile!()
);

fn settings(row: &PgRow) -> Result<ProfileSettings, DataError> {
    Ok(ProfileSettings {
        member_id: row.try_get("member_id")?,
        display_name: row.try_get("display_name")?,
        bio: row.try_get("bio")?,
        public: row.try_get("profile_public")?,
        show_rank: row.try_get("show_rank")?,
        show_trend: row.try_get("show_trend")?,
        featured_nodes: row
            .try_get::<Json<Vec<FeaturedNode>>, _>("featured_nodes")?
            .0,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn check_selection(
    tx: &mut Transaction<'_, Postgres>,
    profile: &mut ProfileSettings,
    writing: bool,
) -> Result<(), DataError> {
    if profile.featured_nodes.is_empty() {
        return Ok(());
    }
    let ids = profile
        .featured_nodes
        .iter()
        .map(|n| n.node_id.as_str())
        .collect::<Vec<_>>();
    let select = concat!(
        "SELECT n.task_id,n.node_id FROM nodes n JOIN tasks t USING (task_id)
         WHERE ",
        accepted_node!(),
        " AND n.node_id = ANY($2) ORDER BY n.node_id"
    );
    // Lock all selected nodes in order, without interleaving task locks. Do not
    // claim an unowned task by pairing its id with a valid node from another.
    let sql = if writing {
        format!("{select} FOR SHARE OF n")
    } else {
        select.to_owned()
    };
    let rows = sqlx::query_as::<_, (String, String)>(&sql)
        .bind(&profile.member_id)
        .bind(ids)
        .fetch_all(&mut **tx)
        .await?;
    profile.featured_nodes.retain(|n| {
        rows.iter()
            .any(|(t, id)| t == &n.task_id && id == &n.node_id)
    });
    Ok(())
}

#[async_trait]
impl ProfileRepository for PgRepositories {
    async fn read_profile(
        &self,
        member: &str,
        viewer: Option<&str>,
        include_work: bool,
    ) -> Result<Option<ProfileRecord>, DataError> {
        let mut tx = self.pool.begin_read_only().await?;
        let row = sqlx::query(READ_PROFILE)
            .bind(member)
            .bind(viewer)
            .fetch_optional(&mut *tx)
            .await?;
        let (mut profile, github_login, roles) = match row {
            Some(row) => {
                let raw: Option<String> = row.try_get("roles")?;
                let roles = raw
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                (settings(&row)?, row.try_get("login")?, roles)
            }
            None if viewer == Some(member) => (ProfileSettings::private(member), None, vec![]),
            None => return Ok(None),
        };
        let work = if include_work {
            contributions::load(&mut tx, &profile).await?
        } else {
            if viewer == Some(profile.member_id.as_str()) {
                check_selection(&mut tx, &mut profile, false).await?;
            }
            ProfileContributions::default()
        };
        tx.commit().await?;
        Ok(Some(ProfileRecord {
            settings: profile,
            github_login,
            roles,
            work,
        }))
    }

    async fn save_profile(
        &self,
        member: &str,
        update: ProfileUpdate,
    ) -> Result<ProfileSettings, DataError> {
        let mut tx = self.pool.begin_read_write().await?;
        // Serialize first writes as well as subsequent partial updates.
        sqlx::query(
            "INSERT INTO contributor_profiles(member_id,github_id)
             VALUES ($1,(SELECT github_id FROM github_members WHERE member_id=$1))
             ON CONFLICT DO NOTHING",
        )
        .bind(member)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(&format!(
            "{READ_PROFILE} AND p.member_id = $1 FOR UPDATE OF p"
        ))
        .bind(member)
        .bind(member)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DataError::Forbidden("profile identity unavailable".into()))?;
        let before = settings(&row)?;
        let mut after = before.clone();
        let requested = update.featured_nodes.as_ref().map(Vec::len);
        update.apply(&mut after);
        check_selection(&mut tx, &mut after, true).await?;
        if requested.is_some_and(|len| len != after.featured_nodes.len()) {
            return Err(DataError::InvalidInput("invalid featured_nodes".into()));
        }
        // Replaying an identical PUT does not advance updated_at.
        if after != before {
            let at = sqlx::query_scalar(
                "UPDATE contributor_profiles
                 SET display_name=$2,bio=$3,profile_public=$4,show_rank=$5,show_trend=$6,
                     featured_nodes=$7,updated_at=GREATEST(updated_at+0.000001,EXTRACT(EPOCH FROM clock_timestamp())::double precision)
                 WHERE member_id=$1 RETURNING updated_at",
            ).bind(member).bind(&after.display_name).bind(&after.bio)
                .bind(after.public).bind(after.show_rank).bind(after.show_trend)
                .bind(Json(&after.featured_nodes)).fetch_one(&mut *tx).await?;
            after.updated_at = Some(at);
        }
        tx.commit().await?;
        Ok(after)
    }

    async fn public_profiles(&self, members: &[String]) -> Result<BTreeSet<String>, DataError> {
        if members.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut tx = self.pool.begin_read_only().await?;
        let keys: Vec<String> = sqlx::query_scalar(concat!(
            "SELECT lower(p.member_id) FROM contributor_profiles p
             LEFT JOIN github_members g ON lower(g.member_id)=lower(p.member_id)
             WHERE p.profile_public AND lower(p.member_id)=ANY($1::text[]) AND ",
            active_profile!()
        ))
        .bind(members)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(keys.into_iter().collect())
    }
}
