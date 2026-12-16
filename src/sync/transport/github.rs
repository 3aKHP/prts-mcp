//! The only authenticated operation is the first hop of a Release list GET.
use super::{TransportError, GITHUB_UA};
use crate::config::DataSource;
use reqwest::{
    header::{HeaderValue, AUTHORIZATION, LOCATION},
    redirect::Policy,
    Client, ClientBuilder, Response, StatusCode, Url,
};

/// Validate once when loading configuration. Debug and header traces redact the value.
#[derive(Clone, Debug, PartialEq)]
pub struct GitHubToken(HeaderValue);

impl std::str::FromStr for GitHubToken {
    type Err = String;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("GITHUB_TOKEN 不能用作 HTTP 请求头".into());
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "GITHUB_TOKEN 不能用作 HTTP 请求头")?;
        value.set_sensitive(true);
        Ok(Self(value))
    }
}

/// Only validated repository names and page numbers can reach the API client.
/// URLs from release metadata and mirror configuration cannot construct this type.
pub(super) struct ReleaseList(Url);

impl ReleaseList {
    pub(super) fn new(source: &DataSource, page: Option<u32>) -> Self {
        let mut url = Url::parse("https://api.github.com/").expect("static GitHub API origin");
        url.set_path(&format!("/repos/{}/releases", source.slug()));
        url.set_query(Some("per_page=100"));
        if let Some(page) = page {
            url.query_pairs_mut().append_pair("page", &page.to_string());
        }
        Self(url)
    }

    pub(super) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

pub(super) struct ReleaseApi {
    client: Client,
    token: Option<GitHubToken>,
}

impl ReleaseApi {
    pub(super) fn new(builder: ClientBuilder, token: Option<GitHubToken>) -> Result<Self, String> {
        let client = builder
            .https_only(true)
            .redirect(Policy::none())
            .user_agent(GITHUB_UA)
            .build()
            .map_err(|_| "无法构建 GitHub API 客户端")?;
        Ok(Self { client, token })
    }

    pub(super) async fn get(&self, list: &ReleaseList) -> Result<Response, TransportError> {
        let mut request = self.client.get(list.0.clone());
        if let Some(token) = &self.token {
            request = request.header(AUTHORIZATION, token.0.clone());
        }
        // A redirect never inherits the PAT, even on the same origin or on a
        // later hop back to GitHub. The caller bounds the whole chain.
        let mut redirects = 0;
        loop {
            let response = request
                .send()
                .await
                .map_err(|e| TransportError::Network(e.without_url().to_string()))?;
            if !matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                return Ok(response);
            }
            if redirects == 10 {
                return Err(TransportError::Network(
                    "too many GitHub API redirects".into(),
                ));
            }
            let next = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| response.url().join(v).ok())
                .filter(|url| {
                    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
                })
                .ok_or_else(|| TransportError::Network("invalid GitHub API redirect".into()))?;
            redirects += 1;
            request = self.client.get(next);
        }
    }
}
