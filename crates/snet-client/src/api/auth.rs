//! `/auth/*`: login, logout, the current principal, password change, and the first administrator.

use crate::client::SnetClient;
use crate::error::ClientResult;
use crate::model::{LoginResponse, Me, OkResponse, UserInfo};
use reqwest::Method;
use serde::Serialize;

#[derive(Serialize)]
struct LoginBody<'a> {
    user: &'a str,
    password: &'a str,
}

#[derive(Serialize)]
struct PasswordBody<'a> {
    old: &'a str,
    new: &'a str,
}

#[derive(Serialize)]
struct BootstrapBody<'a> {
    user: &'a str,
    password: &'a str,
}

impl SnetClient {
    /// `POST /auth/login`. On success this client (and every clone of it) sends the new token
    /// from now on. A wrong user or password is `401` with code `invalid_credentials`; too many
    /// wrong passwords lock the user for 15 minutes.
    pub async fn login(&self, user: &str, password: &str) -> ClientResult<LoginResponse> {
        let answer: LoginResponse = self
            .post_json(&["auth", "login"], &LoginBody { user, password })
            .await?;
        self.set_token(Some(answer.token.clone()));
        Ok(answer)
    }

    /// `POST /auth/logout`. The local token is dropped even when the server cannot be reached.
    pub async fn logout(&self) -> ClientResult<()> {
        let result = self
            .send_empty(self.request(Method::POST, &["auth", "logout"]))
            .await;
        self.set_token(None);
        result
    }

    /// `GET /auth/me`: who the server thinks the caller is, with capabilities. Works without a
    /// token on a loopback server (as the anonymous viewer).
    pub async fn me(&self) -> ClientResult<Me> {
        self.get_json(&["auth", "me"], &[]).await
    }

    /// `POST /auth/password`: change the caller's own password. `old` must be right.
    pub async fn change_password(&self, old: &str, new: &str) -> ClientResult<()> {
        let _: OkResponse = self
            .post_json(&["auth", "password"], &PasswordBody { old, new })
            .await?;
        Ok(())
    }

    /// `POST /auth/bootstrap`: create the first administrator (`sysadmin` + `useradmin`). Only
    /// possible while no user exists and only on a loopback server; otherwise `409` or `403`.
    pub async fn bootstrap(&self, user: &str, password: &str) -> ClientResult<UserInfo> {
        self.post_json(&["auth", "bootstrap"], &BootstrapBody { user, password })
            .await
    }
}
