//! Where to add credits when a model call dies because the account ran out.
//!
//! The hub's API host serves no web pages: billing lives on the website, at
//! `/{namespace}/settings/billing`, under the account the key spends from.

use harness_llm::auth::{host_from_base_url, DEFAULT_OXEN_HOST};
use harness_media::HubRepos;

const WEBSITE: &str = "https://www.oxen.ai";

/// The page that tops up the account behind `base_url`'s key. `None` when the
/// endpoint isn't Oxen's own hub, whose billing page we can't know.
pub async fn top_up_url(base_url: &str) -> Option<String> {
    if host_from_base_url(base_url) != DEFAULT_OXEN_HOST {
        return None;
    }
    let key = crate::connection::effective_api_key(base_url);
    let namespace = match HubRepos::connect(base_url, key).billing_namespace().await {
        Ok(namespace) => Some(namespace),
        Err(e) => {
            tracing::info!("finding the account to top up: {e}");
            None
        }
    };
    Some(billing_page(namespace.as_deref()))
}

/// The namespace's billing page. Without a usable one it is the signed-in
/// user's settings, a click away from billing: guessing an account could put
/// the money in the wrong one.
fn billing_page(namespace: Option<&str>) -> String {
    let plain = |ns: &&str| {
        !ns.is_empty()
            && ns
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match namespace.filter(plain) {
        Some(ns) => format!("{WEBSITE}/{ns}/settings/billing"),
        None => format!("{WEBSITE}/settings/profile"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn billing_page_is_the_namespaces_own_or_the_users_settings() {
        assert_eq!(
            billing_page(Some("ox")),
            "https://www.oxen.ai/ox/settings/billing"
        );
        for unusable in [None, Some(""), Some("a/../b"), Some("a\x1b[0m")] {
            assert_eq!(
                billing_page(unusable),
                "https://www.oxen.ai/settings/profile"
            );
        }
    }

    #[tokio::test]
    async fn other_providers_get_no_oxen_link() {
        assert_eq!(top_up_url("https://openrouter.ai/api/v1").await, None);
        assert_eq!(top_up_url("http://localhost:3001/api/ai").await, None);
    }
}
