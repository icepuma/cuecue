//! `cue login`: the OAuth 2.0 device authorization grant (RFC 8628) against a registry's
//! `/login/device/code` and `/login/oauth/token` endpoints (Go's `cueconfig.RegistryOAuthConfig`
//! with `x/oauth2`), and storing the token in `logins.json`.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::auth::{self, Login};
use crate::config::Env;
use crate::error::Result;
use crate::oci::Client;

/// A failed OAuth request: the HTTP status when the server answered with an error, and the
/// message as `x/oauth2` words it.
#[derive(Debug)]
pub struct OAuthError {
    pub status: Option<u16>,
    pub message: String,
}

/// The server's answer to the device authorization request.
#[derive(Debug)]
pub struct DeviceAuth {
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    device_code: String,
    interval: u64,
    expires_in: Option<u64>,
}

/// An OAuth token as `cue login` stores it.
#[derive(Debug, Default)]
pub struct Token {
    pub access_token: String,
    pub token_type: String,
    pub refresh_token: String,
    /// oauth2's `Token.Expiry`.
    pub expiry: Option<cuecue_stdlib::time::Instant>,
}

/// The OAuth endpoints of one registry host.
#[derive(Debug)]
pub struct OAuth {
    client: Client,
    base: String,
}

impl OAuth {
    pub fn new(env: Env, host: &str, insecure: bool) -> Self {
        let scheme = if insecure { "http" } else { "https" };
        OAuth {
            client: Client::new(env),
            base: format!("{scheme}://{host}"),
        }
    }

    fn post(&self, path: &str, form: &[(&str, &str)]) -> std::result::Result<Value, OAuthError> {
        let (status, body) = self
            .client
            .post_form(
                &format!("{}{path}", self.base),
                form,
                Some((
                    "request body can contain sensitive data when logging in",
                    "response body can contain sensitive data when logging in",
                )),
            )
            .map_err(|message| OAuthError {
                status: None,
                message,
            })?;
        let v: Option<Value> = serde_json::from_slice(&body).ok();
        if (200..300).contains(&status) {
            return v.ok_or_else(|| OAuthError {
                status: None,
                message: "oauth2: cannot parse json response".into(),
            });
        }
        // `oauth2.RetrieveError.Error`.
        let s = |k: &str| {
            v.as_ref()
                .and_then(|v| v.get(k))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let code = s("error");
        let message = if code.is_empty() {
            format!(
                "oauth2: cannot fetch token: {status} {}\nResponse: {}",
                crate::oci::status_text(status),
                String::from_utf8_lossy(&body)
            )
        } else {
            let mut m = format!("oauth2: {code:?}");
            for k in ["error_description", "error_uri"] {
                let x = s(k);
                if !x.is_empty() {
                    let _ = write!(m, " {x:?}");
                }
            }
            m
        };
        Err(OAuthError {
            status: Some(status),
            message,
        })
    }

    /// `Config.DeviceAuth`.
    pub fn device_auth(&self) -> std::result::Result<DeviceAuth, OAuthError> {
        let v = self.post("/login/device/code", &[])?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        Ok(DeviceAuth {
            user_code: s("user_code"),
            verification_uri: s("verification_uri"),
            verification_uri_complete: s("verification_uri_complete"),
            device_code: s("device_code"),
            interval: v.get("interval").and_then(Value::as_u64).unwrap_or(0),
            expires_in: v.get("expires_in").and_then(Value::as_u64),
        })
    }

    /// `Config.DeviceAccessToken`: polls the token endpoint until the user approves.
    pub fn device_access_token(&self, da: &DeviceAuth) -> std::result::Result<Token, String> {
        let deadline = da
            .expires_in
            .map(|e| std::time::Instant::now() + Duration::from_secs(e));
        // RFC 8628 section 3.5: five seconds unless the server says otherwise.
        let mut interval = if da.interval == 0 { 5 } else { da.interval };
        loop {
            std::thread::sleep(Duration::from_secs(interval));
            if deadline.is_some_and(|d| std::time::Instant::now() > d) {
                return Err("context deadline exceeded".into());
            }
            match self.post(
                "/login/oauth/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", &da.device_code),
                ],
            ) {
                Ok(v) => {
                    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
                    return Ok(Token {
                        access_token: s("access_token"),
                        token_type: s("token_type"),
                        refresh_token: s("refresh_token"),
                        expiry: v
                            .get("expires_in")
                            .and_then(Value::as_i64)
                            .filter(|&e| e > 0)
                            .map(auth::expiry_in),
                    });
                }
                Err(e) if e.message == "oauth2: \"authorization_pending\"" => {}
                Err(e) if e.message == "oauth2: \"slow_down\"" => interval += 5,
                Err(e) => return Err(e.message),
            }
        }
    }
}

/// `cueconfig.UpdateRegistryLogin`: stores `tok` for `host` in the `logins.json` at `path`.
pub fn store_login(path: &Path, host: &str, tok: Token) -> Result<()> {
    auth::update_login(
        path,
        host,
        &Login {
            access_token: tok.access_token,
            token_type: tok.token_type,
            refresh_token: tok.refresh_token,
            expiry: tok.expiry,
        },
    )
}
