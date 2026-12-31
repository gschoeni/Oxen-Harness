//! The hub's repository API, for the few calls the harness makes about
//! repositories themselves (not files in them): who the key belongs to,
//! whether `namespace/name` exists, and creating one.
//!
//! Used by the media uploader, which needs the account's `playground`. The
//! endpoints, all under the hub's `/api` root:
//!
//! - `GET /authorize` → `{ user: { username } }` (the key's own user), or
//!   `{ api_key: { team: { name } } }` for a team's key
//! - `GET /repos/{namespace}/{name}` → 2xx when it exists and the key can
//!   see it, 403/404 otherwise
//! - `POST /repos/` `{ name, namespace?, description, visibility }` →
//!   creates under `namespace` (a user or an organization the key's user
//!   belongs to); without one, under the key's own user

use std::time::Duration;

use serde_json::Value;

pub use crate::upload::UploadError as HubError;

/// The billing lookup only sharpens a link in an error report, so it must not
/// hold the report up.
const BILLING_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// One hub, one key.
#[derive(Clone)]
pub struct HubRepos {
    http: reqwest::Client,
    api_root: String,
    api_key: String,
}

/// What to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRepo<'a> {
    /// The repository name (no namespace).
    pub name: &'a str,
    /// The user or organization to create it under; `None` = the key's user.
    pub namespace: Option<&'a str>,
    pub description: &'a str,
    pub public: bool,
    /// Mark it a workbench repo (the hub's own uploads convention).
    pub workbench: bool,
}

impl HubRepos {
    /// `api_root` is the hub's `/api` root (see
    /// [`crate::queue::api_root_from_base`]). The client must not send a
    /// User-Agent containing "oxen" (see [`harness_http::user_agent`]).
    pub fn new(
        http: reqwest::Client,
        api_root: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            http,
            api_root: api_root.into(),
            api_key: api_key.into(),
        }
    }

    /// [`HubRepos::new`] from the inference base URL (`…/api/ai`) or the
    /// `/api` root, with a client whose User-Agent the hub won't mistake for
    /// the Oxen CLI.
    pub fn connect(base_url: &str, api_key: impl Into<String>) -> Self {
        let http = harness_http::client();
        Self::new(http, crate::queue::api_root_from_base(base_url), api_key)
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub(crate) fn api_root(&self) -> &str {
        &self.api_root
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    /// Who the key is. There is no `/users/me` (that path is the profile of a
    /// user literally named "me"). A key the hub doesn't accept gets a 400
    /// here, not a 401.
    async fn authorize(&self, timeout: Duration) -> Result<Value, HubError> {
        let res = send(
            self.http
                .get(format!("{}/authorize", self.api_root))
                .bearer_auth(&self.api_key)
                .timeout(timeout),
            true,
        )
        .await?;
        if res.status() == reqwest::StatusCode::BAD_REQUEST {
            return Err(HubError::Unauthorized);
        }
        body(res).await
    }

    /// The username this API key belongs to.
    pub async fn whoami(&self) -> Result<String, HubError> {
        self.authorize(Duration::from_secs(30))
            .await?
            .pointer("/user/username")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| HubError::Json("authorize carried no username".into()))
    }

    /// The namespace whose credits this key spends on model calls: the team's
    /// for a team key, otherwise the user's own.
    pub async fn billing_namespace(&self) -> Result<String, HubError> {
        let caller = self.authorize(BILLING_LOOKUP_TIMEOUT).await?;
        caller
            .pointer("/api_key/team/name")
            .or_else(|| caller.pointer("/user/username"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| HubError::Json("authorize named no user or team".into()))
    }

    /// Whether `namespace/name` exists and this key can see it (a 403 reads
    /// as "not for this key", not as an error — another namespace may be).
    pub async fn repo_exists(&self, namespace: &str, name: &str) -> Result<bool, HubError> {
        let res = send(
            self.http
                .get(format!("{}/repos/{namespace}/{name}", self.api_root))
                .bearer_auth(&self.api_key)
                .timeout(Duration::from_secs(30)),
            true,
        )
        .await?;
        match res.status().as_u16() {
            200..=299 => Ok(true),
            401 => Err(HubError::Unauthorized),
            403 | 404 => Ok(false),
            other => {
                let text = res.text().await.unwrap_or_default();
                Err(HubError::Api {
                    status: other,
                    message: format!("checking {namespace}/{name}: {}", error_message(&text)),
                })
            }
        }
    }

    /// Create a repository. The hub answers with the created repository's
    /// JSON; only success matters here.
    pub async fn create_repo(&self, repo: NewRepo<'_>) -> Result<(), HubError> {
        let mut json = serde_json::json!({
            "name": repo.name,
            "description": repo.description,
            "visibility": if repo.public { "public" } else { "private" },
        });
        if let Some(ns) = repo.namespace.map(str::trim).filter(|ns| !ns.is_empty()) {
            json["namespace"] = Value::String(ns.to_string());
        }
        if repo.workbench {
            json["workbench"] = Value::Bool(true);
        }
        // Creating is not safe to repeat blindly (a 5xx may have created
        // it); only a 429 or a connect failure is re-sent.
        let res = send(
            self.http
                .post(format!("{}/repos/", self.api_root))
                .bearer_auth(&self.api_key)
                .json(&json)
                .timeout(Duration::from_secs(60)),
            false,
        )
        .await?;
        body::<Value>(res).await.map(drop)
    }
}

/// The retry schedule for hub calls: [`harness_http::Backoff::brief`], with
/// its waits collapsed in this crate's unit tests so a mocked outage costs
/// retries, not seconds of wall-clock.
pub(crate) fn backoff() -> harness_http::Backoff {
    let brief = harness_http::Backoff::brief();
    if cfg!(test) {
        brief.without_waits()
    } else {
        brief
    }
}

/// Send a hub request with the brief retry schedule (rate limits and blips
/// are retried after a jittered wait, honoring `Retry-After`), mapping a
/// transport failure to [`HubError::Http`]. `safe_to_repeat` is false for a
/// request with side effects — see [`harness_http::send_with_retry`].
pub(crate) async fn send(
    request: reqwest::RequestBuilder,
    safe_to_repeat: bool,
) -> Result<reqwest::Response, HubError> {
    harness_http::send_with_retry(request, &backoff(), safe_to_repeat)
        .await
        .map_err(|e| HubError::Http(e.to_string()))
}

/// Parse a hub response: 401 → [`HubError::Unauthorized`], any other
/// non-2xx → [`HubError::Api`] with the hub's own message, else the JSON.
pub(crate) async fn body<T: serde::de::DeserializeOwned>(
    res: reqwest::Response,
) -> Result<T, HubError> {
    let status = res.status();
    let text = res
        .text()
        .await
        .map_err(|e| HubError::Http(e.to_string()))?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(HubError::Unauthorized);
    }
    if !status.is_success() {
        return Err(HubError::Api {
            status: status.as_u16(),
            message: error_message(&text),
        });
    }
    serde_json::from_str(&text).map_err(|e| {
        HubError::Json(format!(
            "{e} (body: {})",
            text.chars().take(200).collect::<String>()
        ))
    })
}

/// The human-readable reason in a hub error body (`{"error": "..."}` or
/// `{"error": {"detail"|"message"|"title"|"type": "..."}}`), else the raw
/// text, clipped.
pub(crate) fn error_message(text: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return text.chars().take(300).collect();
    };
    if let Some(err) = v.get("error") {
        if let Some(s) = err.as_str() {
            return s.to_string();
        }
        for key in ["detail", "message", "title", "type"] {
            if let Some(s) = err.get(key).and_then(Value::as_str) {
                return s.to_string();
            }
        }
    }
    text.chars().take(300).collect()
}

/// The web page for `namespace/name` on the hub whose API base is
/// `base_url` (either the `/api/ai` inference base or the `/api` root).
pub fn repo_web_url(base_url: &str, namespace: &str, name: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let origin = trimmed
        .strip_suffix("/api/ai")
        .or_else(|| trimmed.strip_suffix("/api"))
        .unwrap_or(trimmed);
    format!("{origin}/{namespace}/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repos(server: &mockito::Server) -> HubRepos {
        HubRepos::new(
            reqwest::Client::new(),
            format!("{}/api", server.url()),
            "key",
        )
    }

    #[tokio::test]
    async fn whoami_reads_the_username() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("GET", "/api/authorize")
            .match_header("authorization", "Bearer key")
            .with_body(r#"{"user":{"username":"greg"}}"#)
            .create_async()
            .await;
        assert_eq!(repos(&server).whoami().await.unwrap(), "greg");
    }

    #[tokio::test]
    async fn billing_namespace_is_the_team_for_a_team_key_and_the_user_otherwise() {
        for (reply, expected) in [
            (r#"{"user":{"username":"greg"}}"#, "greg"),
            (
                r#"{"user":{"name":"CI key"},"api_key":{"name":"CI key","team":{"name":"ox"}}}"#,
                "ox",
            ),
        ] {
            let mut server = mockito::Server::new_async().await;
            let _m = server
                .mock("GET", "/api/authorize")
                .match_header("authorization", "Bearer key")
                .with_body(reply)
                .create_async()
                .await;
            assert_eq!(repos(&server).billing_namespace().await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn whoami_reads_a_rejected_key_as_unauthorized() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("GET", "/api/authorize")
            .with_status(400)
            .with_body(r#"{"error":"unauthenticated"}"#)
            .create_async()
            .await;
        assert!(matches!(
            repos(&server).whoami().await,
            Err(HubError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn exists_maps_404_and_403_to_false_and_401_to_unauthorized() {
        let mut server = mockito::Server::new_async().await;
        let _a = server
            .mock("GET", "/api/repos/ox/a")
            .with_status(200)
            .with_body("{}")
            .create_async()
            .await;
        let _b = server
            .mock("GET", "/api/repos/ox/b")
            .with_status(404)
            .create_async()
            .await;
        let _c = server
            .mock("GET", "/api/repos/ox/c")
            .with_status(403)
            .create_async()
            .await;
        let _d = server
            .mock("GET", "/api/repos/ox/d")
            .with_status(401)
            .create_async()
            .await;
        let r = repos(&server);
        assert!(r.repo_exists("ox", "a").await.unwrap());
        assert!(!r.repo_exists("ox", "b").await.unwrap());
        assert!(!r.repo_exists("ox", "c").await.unwrap());
        assert!(matches!(
            r.repo_exists("ox", "d").await,
            Err(HubError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn create_sends_namespace_and_visibility() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("POST", "/api/repos/")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::PartialJsonString(
                    r#"{"name":"art","namespace":"ox","visibility":"private"}"#.into(),
                ),
            ]))
            .with_status(201)
            .with_body(r#"{"repository":{"name":"art"}}"#)
            .create_async()
            .await;
        repos(&server)
            .create_repo(NewRepo {
                name: "art",
                namespace: Some("ox"),
                description: "d",
                public: false,
                workbench: false,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn create_surfaces_the_hubs_reason() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("POST", "/api/repos/")
            .with_status(422)
            .with_body(r#"{"error":{"detail":"name already taken"}}"#)
            .create_async()
            .await;
        let err = repos(&server)
            .create_repo(NewRepo {
                name: "art",
                namespace: None,
                description: "",
                public: false,
                workbench: false,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, HubError::Api { status: 422, ref message } if message == "name already taken"),
            "{err}"
        );
    }

    #[test]
    fn web_url_strips_the_api_suffixes() {
        assert_eq!(
            repo_web_url("https://hub.oxen.ai/api/ai", "ox", "art"),
            "https://hub.oxen.ai/ox/art"
        );
        assert_eq!(
            repo_web_url("https://hub.oxen.ai/api", "ox", "art"),
            "https://hub.oxen.ai/ox/art"
        );
        assert_eq!(
            repo_web_url("http://localhost:3001/", "ox", "art"),
            "http://localhost:3001/ox/art"
        );
    }
}
