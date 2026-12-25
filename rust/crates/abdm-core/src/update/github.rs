//! Asking GitHub for the latest release and for the files in it.

use super::failed;
use crate::{Error, Result, http};
use reqwest::{Client, Response, StatusCode, header};
use serde::Deserialize;
use std::fmt;
use url::Url;

const USER_AGENT: &str = "ab-download-manager-rs-updater";
const API_VERSION: &str = "2022-11-28";
const MAX_RELEASE_JSON: usize = 4 * 1024 * 1024;

/// Where updates come from: a repository on GitHub, which may be private.
#[derive(Clone)]
pub struct Source {
    /// GitHub's API: `https://api.github.com` (tests have a server of their own).
    pub api_base: Url,
    /// `owner/name`.
    pub repo: String,
    /// A read-only token, needed only for a private repository.
    pub token: Option<String>,
}

impl fmt::Debug for Source {
    /// Without the token, which does not belong in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Source").field("api_base", &self.api_base.as_str()).field("repo", &self.repo).finish_non_exhaustive()
    }
}

/// What GitHub says about a release, as far as it matters here.
#[derive(Debug, Deserialize)]
pub(super) struct Release {
    #[serde(default)]
    pub(super) draft: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

impl Release {
    pub(super) fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// A file of a release.
#[derive(Debug, Deserialize)]
pub(super) struct Asset {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) size: u64,
}

impl Source {
    /// The repository `owner/name` on github.com. An empty `token` stands for none.
    pub fn github(repo: &str, token: &str) -> Result<Self> {
        validate_repo(repo)?;
        let token = token.trim();
        if !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(failed("the GitHub token contains invalid characters"));
        }
        Ok(Self {
            api_base: Url::parse("https://api.github.com").map_err(|_| failed("invalid update URL"))?,
            repo: repo.to_owned(),
            token: (!token.is_empty()).then(|| token.to_owned()),
        })
    }

    pub(super) async fn latest_release(&self, client: &Client) -> Result<Release> {
        let response = self.get(client, "releases/latest", "application/vnd.github+json").await?;
        serde_json::from_slice(&read(response, MAX_RELEASE_JSON).await?).map_err(|_| failed("unexpected reply from GitHub"))
    }

    /// The content of the release file with this id.
    pub(super) async fn asset(&self, client: &Client, id: u64) -> Result<Response> {
        self.get(client, &format!("releases/assets/{id}"), "application/octet-stream").await
    }

    async fn get(&self, client: &Client, path: &str, accept: &str) -> Result<Response> {
        let url = self.api_base.join(&format!("repos/{}/{path}", self.repo)).map_err(|_| failed("invalid update URL"))?;
        let mut request = client
            .get(url)
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ACCEPT, accept)
            .header("X-GitHub-Api-Version", API_VERSION);
        if let Some(token) = &self.token {
            // Only the API gets it: it is dropped when GitHub redirects to its download servers,
            // which are another host.
            request = request.bearer_auth(token);
        }
        let response = http::send(client, request).await?;
        if response.status().is_success() { Ok(response) } else { Err(self.explain(response.status())) }
    }

    /// What it means that GitHub did not answer with a success.
    fn explain(&self, status: StatusCode) -> Error {
        match status.as_u16() {
            404 if self.token.is_none() => {
                failed("no release found (if the repository is private, add a read-only GitHub token in Settings)")
            }
            404 => failed("no release found in the update repository"),
            401 | 403 => failed("GitHub refused the request (check the token, or try again later)"),
            other => Error::HttpStatus(other),
        }
    }
}

/// Everything in a reply that may not have more than `max` bytes.
pub(super) async fn read(response: Response, max: usize) -> Result<Vec<u8>> {
    http::read_limited(response, max).await?.ok_or_else(|| failed("response too large"))
}

/// Accept only `owner/name`, with the characters that GitHub allows: this becomes a part of
/// the address that is asked.
pub fn validate_repo(repo: &str) -> Result<()> {
    let is_name = |part: &str| {
        (1..=100).contains(&part.len())
            && !matches!(part, "." | "..")
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    match repo.split_once('/') {
        Some((owner, name)) if is_name(owner) && is_name(name) => Ok(()),
        _ => Err(failed("the update repository must look like owner/name")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories() {
        assert!(validate_repo("owner/ab-download-manager_rs.x").is_ok());
        for bad in ["", "a", "a/", "/b", "a/b/c", "../x", "a/..", "a/b?x=1", "a /b", "a/b#", "a/ü"] {
            assert!(validate_repo(bad).is_err(), "{bad}");
            assert!(Source::github(bad, "").is_err(), "{bad}");
        }
        assert!(validate_repo(&format!("a/{}", "b".repeat(101))).is_err());
    }

    #[test]
    fn tokens() {
        assert_eq!(Source::github("a/b", " ").unwrap().token, None);
        let source = Source::github("a/b", " github_pat_secret\n").unwrap();
        assert_eq!(source.token.as_deref(), Some("github_pat_secret"));
        assert!(!format!("{source:?}").contains("secret"), "{source:?}");
        // Nothing can be smuggled into the request behind it.
        assert!(Source::github("a/b", "tok\r\nX: y").is_err());
    }
}
