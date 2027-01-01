use super::{Error, SignedAsset};
use futures_util::{stream, StreamExt, TryStreamExt};
use pm_domain::olean::Registration;
use reqwest::{header, redirect, Client, StatusCode, Url};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

pub(super) struct GitHub {
    client: Client,
    token: Option<String>,
    in_flight: Semaphore,
    #[cfg(any(test, feature = "olean-loopback-test"))]
    api: String,
}

impl GitHub {
    pub(super) fn new(token: Option<String>) -> Result<Self, String> {
        let client = Client::builder()
            .user_agent("ProofMesh-Host")
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| "could not initialize cache HTTP client".to_owned())?;
        Ok(Self {
            client,
            in_flight: Semaphore::new(16),
            token: token.filter(|s| !s.trim().is_empty()),
            #[cfg(any(test, feature = "olean-loopback-test"))]
            api: "https://api.github.com".to_owned(),
        })
    }

    pub(super) fn configured(&self) -> bool {
        self.token.is_some()
    }

    // Reserve the first request's own slot before debiting a member. A busy
    // Host must not burn their quota waiting for a chance to contact GitHub.
    pub(super) async fn admit(&self) -> Result<SemaphorePermit<'_>, Error> {
        tokio::time::timeout(Duration::from_secs(3), self.in_flight.acquire())
            .await
            .map_err(|_| Error::Upstream)?
            .map_err(|_| Error::Upstream)
    }

    pub(super) async fn resolve(
        &self,
        entry: &Registration,
        mut first: Option<SemaphorePermit<'_>>,
    ) -> Result<Vec<SignedAsset>, Error> {
        // A slow link must not stall the other slots. Large manifests may
        // use half the pool when idle. Every request shares the same cap.
        let width = if entry.assets.len() > 32 && self.in_flight.available_permits() >= 8 {
            8
        } else {
            4
        };
        let mut signed: Vec<_> = stream::iter(0..entry.assets.len())
            .map(|i| {
                let permit = first.take();
                async move {
                    let asset = &entry.assets[i];
                    let url = if entry.snapshot.visibility == "public" {
                        format!(
                            "https://github.com/{}/releases/download/{}/{}",
                            entry.github_repo, entry.release_tag, asset.asset_name
                        )
                    } else {
                        let _permit = match permit {
                            Some(permit) => permit,
                            None => self
                                .in_flight
                                .acquire()
                                .await
                                .map_err(|_| Error::Upstream)?,
                        };
                        self.private_location(&entry.github_repo, asset.asset_id)
                            .await?
                    };
                    Ok::<_, Error>((
                        i,
                        SignedAsset {
                            asset: asset.clone(),
                            url,
                        },
                    ))
                }
            })
            .buffer_unordered(width)
            .try_collect()
            .await?;
        signed.sort_unstable_by_key(|(i, _)| *i);
        Ok(signed.into_iter().map(|(_, asset)| asset).collect())
    }

    async fn private_location(&self, repo: &str, id: i64) -> Result<String, Error> {
        let token = self.token.as_deref().ok_or(Error::Unconfigured)?;
        #[cfg(not(any(test, feature = "olean-loopback-test")))]
        let api = "https://api.github.com";
        #[cfg(any(test, feature = "olean-loopback-test"))]
        let api = &self.api;
        let response = self
            .client
            .get(format!("{api}/repos/{repo}/releases/assets/{id}"))
            .bearer_auth(token)
            .header(header::ACCEPT, "application/octet-stream")
            .send()
            .await
            .map_err(|_| Error::Upstream)?;
        // Even a successful 200 may contain the archive. Never consume a body.
        if response.status() != StatusCode::FOUND {
            return Err(Error::Upstream);
        }
        let mut values = response.headers().get_all(header::LOCATION).iter();
        let value = values
            .next()
            .and_then(|v| v.to_str().ok())
            .ok_or(Error::Upstream)?;
        if values.next().is_some() || !safe_location(value, token) {
            return Err(Error::Upstream);
        }
        Ok(value.to_owned())
    }
}

fn safe_location(value: &str, token: &str) -> bool {
    if value.len() > 8192
        || value.contains(token)
        || value.contains(['\\', '#'])
        || !value.bytes().all(|c| c.is_ascii_graphic())
    {
        return false;
    }
    // Check the raw authority before URL normalization can hide an explicit port.
    let Some((host, _)) = value
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    if !matches!(
        host,
        "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
    ) {
        return false;
    }
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    url.host_str() == Some(host)
        && url.path() != "/"
        && !url.path().starts_with("//")
        && !url.path().contains('%')
        && url.query().is_some_and(|q| !q.is_empty())
        && !url
            .query_pairs()
            .any(|(k, v)| k.contains(token) || v.contains(token))
}

#[cfg(test)]
#[test]
fn olean_private_asset_hosts_share_location_checks() {
    for host in [
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ] {
        let base = format!("https://{host}");
        let token = "fixture_token";
        assert!(safe_location(&format!("{base}/asset?sig=fixture"), token));
        for suffix in [
            ":443/asset?sig=fixture",
            ".invalid/asset?sig=fixture",
            "@other.invalid/asset?sig=fixture",
            "//asset?sig=fixture",
            "/asset",
            "/asset?sig=fixture%5Ftoken",
            "/asset?sig=fixture#fragment",
        ] {
            assert!(!safe_location(&format!("{base}{suffix}"), token));
        }
    }
}

#[cfg(any(test, feature = "olean-loopback-test"))]
impl GitHub {
    #[cfg(test)]
    pub(super) fn occupy_all_slots(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.in_flight.try_acquire_many(16).unwrap()
    }

    pub(super) fn mock(&mut self, api: String) {
        assert!(api.starts_with("http://127.0.0.1:"));
        self.api = api;
    }
}
