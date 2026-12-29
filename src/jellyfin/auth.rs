use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::{Method, StatusCode};
use serde::Deserialize;

use super::wire::Authenticated;
use super::Http;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const QUICK_CONNECT_WAIT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct Account {
    pub server_id: Option<String>,
    pub token: String,
    pub user_id: String,
    pub user_name: Option<String>,
}

impl From<Authenticated> for Account {
    fn from(wire: Authenticated) -> Self {
        Self {
            server_id: wire.server_id,
            token: wire.access_token,
            user_id: wire.user.id,
            user_name: wire.user.name,
        }
    }
}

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

// A failed poll is not a refusal: the viewer may be approving the code on the same
// flaky network.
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
                tracing::debug!(error = %e.without_url(), "QuickConnect poll failed, trying again");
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
        server_id: None,
        token: key.to_string(),
        user_id: found.id,
        user_name: found.name,
    })
}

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
