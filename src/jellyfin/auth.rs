//! Signing in to a Jellyfin server, three ways.
//!
//! QuickConnect is the counterpart of Plex's PIN: a code shown here, approved from any
//! client already signed in. It has to be switched on server-side, so a name and password
//! is the fallback, and a pasted API key is there for anyone who would rather hand over
//! neither.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::{Method, StatusCode};
use serde::Deserialize;

use super::wire::Authenticated;
use super::Http;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How long a code is worth waiting on. The server forgets a request after ten minutes,
/// and polling past that would only ask about a secret nobody can approve any more.
const QUICK_CONNECT_WAIT: Duration = Duration::from_secs(600);

/// What signing in leaves us holding, however it was done.
#[derive(Debug, Clone)]
pub struct Account {
    pub token: String,
    pub user_id: String,
    pub user_name: Option<String>,
}

impl From<Authenticated> for Account {
    fn from(wire: Authenticated) -> Self {
        Self {
            token: wire.access_token,
            user_id: wire.user.id,
            user_name: wire.user.name,
        }
    }
}

/// A QuickConnect request under way. `code` is for the viewer; the secret is ours.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Pending {
    pub code: String,
    secret: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct State {
    authenticated: bool,
}

pub async fn quick_connect_enabled(http: &Http, base: &str) -> Result<bool> {
    http.request(Method::GET, &format!("{base}/QuickConnect/Enabled"), None)
        .send()
        .await
        .context("asking whether QuickConnect is on")?
        .error_for_status()?
        .json()
        .await
        .context("reading whether QuickConnect is on")
}

pub async fn initiate(http: &Http, base: &str) -> Result<Pending> {
    http.request(Method::POST, &format!("{base}/QuickConnect/Initiate"), None)
        .send()
        .await
        .context("starting QuickConnect")?
        .error_for_status()
        .context("the server would not start QuickConnect")?
        .json()
        .await
        .context("reading the QuickConnect code")
}

/// Wait for somebody to approve the code, then sign in with it.
///
/// A request that fails in transit is not a refusal: the viewer may be approving the code
/// on the same flaky network, and giving up on the first dropped poll would throw away a
/// code they are halfway through typing. Only the server saying it has forgotten the
/// secret, or the wait running out, ends it.
pub async fn wait(http: &Http, base: &str, pending: &Pending) -> Result<Account> {
    let deadline = tokio::time::Instant::now() + QUICK_CONNECT_WAIT;
    let url = format!("{base}/QuickConnect/Connect");
    loop {
        if tokio::time::Instant::now() >= deadline {
            bail!("the QuickConnect code expired before it was approved");
        }
        tokio::time::sleep(POLL_INTERVAL).await;

        let response = match http
            .request(Method::GET, &url, None)
            .query(&[("secret", &pending.secret)])
            .send()
            .await
        {
            Ok(response) => response,
            Err(e) => {
                tracing::debug!(error = %e, "QuickConnect poll failed, trying again");
                continue;
            }
        };
        match response.status() {
            StatusCode::NOT_FOUND => bail!("the server forgot the QuickConnect code"),
            status if !status.is_success() => {
                tracing::debug!(%status, "QuickConnect poll refused, trying again");
                continue;
            }
            _ => {}
        }
        let state: State = response
            .json()
            .await
            .context("reading QuickConnect state")?;
        if state.authenticated {
            break;
        }
    }

    let authenticated: Authenticated = http
        .request(
            Method::POST,
            &format!("{base}/Users/AuthenticateWithQuickConnect"),
            None,
        )
        .json(&serde_json::json!({ "Secret": pending.secret }))
        .send()
        .await
        .context("signing in with QuickConnect")?
        .error_for_status()
        .context("the server would not sign in with the approved code")?
        .json()
        .await
        .context("reading the sign-in")?;
    Ok(authenticated.into())
}

pub async fn by_name(http: &Http, base: &str, user: &str, password: &str) -> Result<Account> {
    let response = http
        .request(
            Method::POST,
            &format!("{base}/Users/AuthenticateByName"),
            None,
        )
        .json(&serde_json::json!({ "Username": user, "Pw": password }))
        .send()
        .await
        .context("signing in")?;
    if response.status() == StatusCode::UNAUTHORIZED {
        bail!("the server did not accept that name and password");
    }
    let authenticated: Authenticated = response
        .error_for_status()?
        .json()
        .await
        .context("reading the sign-in")?;
    Ok(authenticated.into())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    id: String,
    name: Option<String>,
}

/// An API key belongs to no user, so it cannot say whose library to show. The viewer
/// names one, and the key - which may list every user - is asked who that is.
pub async fn by_key(http: &Http, base: &str, key: &str, user: &str) -> Result<Account> {
    let response = http
        .request(Method::GET, &format!("{base}/Users"), Some(key))
        .send()
        .await
        .context("checking the API key")?;
    if response.status() == StatusCode::UNAUTHORIZED {
        bail!("the server did not accept that API key");
    }
    let users: Vec<User> = response
        .error_for_status()?
        .json()
        .await
        .context("reading the server's users")?;
    let found = users
        .into_iter()
        .find(|u| {
            u.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(user))
        })
        .with_context(|| format!("the server has no user called '{user}'"))?;
    Ok(Account {
        token: key.to_string(),
        user_id: found.id,
        user_name: found.name,
    })
}

/// `Ok(false)` only when the server says the token is no good. A server that cannot be
/// reached says nothing about the token, and a token is never thrown away on silence.
pub async fn validate(http: &Http, base: &str, token: &str) -> Result<bool> {
    let response = http
        .request(Method::GET, &format!("{base}/System/Info"), Some(token))
        .send()
        .await
        .context("checking the stored token")?;
    match response.status() {
        status if status.is_success() => Ok(true),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Ok(false),
        other => bail!("the server answered HTTP {other} while checking the token"),
    }
}
