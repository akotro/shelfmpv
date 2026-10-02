use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::{Method, StatusCode};
use serde::Deserialize;

use super::client::{Http, PRODUCT};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pin {
    pub id: i64,
    pub code: String,
    pub auth_token: Option<String>,
    #[serde(default)]
    pub expires_in: i64,
}

pub async fn create_pin(http: &Http) -> Result<Pin> {
    http.request(Method::POST, &format!("{}/api/v2/pins", http.plex_tv()))
        .query(&[("strong", "true")])
        .send()
        .await
        .context("creating plex.tv PIN")?
        .error_for_status()?
        .json()
        .await
        .context("parsing plex.tv PIN")
}

pub fn auth_url(client_id: &str, code: &str) -> String {
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("clientID", client_id)
        .append_pair("code", code)
        .append_pair("context[device][product]", PRODUCT)
        .finish();
    format!("https://app.plex.tv/auth#?{query}")
}

/// Poll until the user claims the PIN, or it expires.
pub async fn poll_pin(http: &Http, pin: &Pin) -> Result<String> {
    let deadline = tokio::time::Instant::now()
        + Duration::from_secs(if pin.expires_in > 0 {
            pin.expires_in as u64
        } else {
            900
        });

    loop {
        if tokio::time::Instant::now() >= deadline {
            bail!("PIN expired before it was claimed");
        }
        tokio::time::sleep(POLL_INTERVAL).await;

        let claimed: Pin = http
            .get(&format!("{}/api/v2/pins/{}", http.plex_tv(), pin.id))
            .query(&[("code", &pin.code)])
            .send()
            .await
            .context("checking plex.tv PIN")?
            .error_for_status()?
            .json()
            .await
            .context("parsing plex.tv PIN check")?;

        if let Some(token) = claimed.auth_token {
            return Ok(token);
        }
    }
}

/// `Ok(false)` means the token is genuinely rejected. Network failures are errors, not
/// invalidations - never discard a token just because plex.tv was unreachable.
pub async fn validate(http: &Http, token: &str) -> Result<bool> {
    let response = http
        .get(&format!("{}/api/v2/user", http.plex_tv()))
        .header("X-Plex-Token", token)
        .send()
        .await
        .context("validating token with plex.tv")?;

    match response.status() {
        StatusCode::OK => Ok(true),
        StatusCode::UNAUTHORIZED => Ok(false),
        other => bail!("plex.tv returned HTTP {other} while validating token"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_auth_url_percent_encodes_the_bracketed_context_key() {
        let url = auth_url("client-uuid", "AB12");
        assert_eq!(
            url,
            "https://app.plex.tv/auth#?clientID=client-uuid&code=AB12\
             &context%5Bdevice%5D%5Bproduct%5D=shelfmpv"
        );
    }

    #[test]
    fn the_auth_url_escapes_codes_that_need_it() {
        let url = auth_url("a b", "c&d");
        assert!(url.contains("clientID=a+b"));
        assert!(url.contains("code=c%26d"));
    }
}
