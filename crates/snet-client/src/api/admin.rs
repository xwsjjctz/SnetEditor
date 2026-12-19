//! `/users` (administration, needs `user.admin` and a session) and `/audit` (needs `audit.read`).

use super::query_pairs;
use crate::client::SnetClient;
use crate::error::ClientResult;
use crate::model::{AuditPage, AuditQuery, UserInfo, UserPatch};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct CreateUserBody<'a> {
    name: &'a str,
    password: &'a str,
    roles: &'a [String],
}

#[derive(Deserialize)]
struct UserList {
    users: Vec<UserInfo>,
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl SnetClient {
    /// `GET /users`: every account with its roles and state.
    pub async fn users(&self) -> ClientResult<Vec<UserInfo>> {
        let answer: UserList = self.get_json(&["users"], &[]).await?;
        Ok(answer.users)
    }

    /// `POST /users`: create an account. `roles` are names from the fixed role table
    /// (`viewer`, `operator`, `engineer`, `sysadmin`, `useradmin`, `auditor`). The password must
    /// be at least 8 characters.
    pub async fn create_user(
        &self,
        name: &str,
        password: &str,
        roles: &[String],
    ) -> ClientResult<UserInfo> {
        self.post_json(
            &["users"],
            &CreateUserBody {
                name,
                password,
                roles,
            },
        )
        .await
    }

    /// `PATCH /users/{name}`: change roles, disable or enable, or reset the password. Refused when
    /// it would leave no enabled administrator.
    pub async fn update_user(&self, name: &str, patch: &UserPatch) -> ClientResult<UserInfo> {
        self.patch_json(&["users", name], patch).await
    }

    /// `DELETE /users/{name}`. Refused for the last administrator.
    pub async fn delete_user(&self, name: &str) -> ClientResult<()> {
        self.delete_empty(&["users", name]).await
    }

    /// `GET /audit`: the audit log, newest first (the limit is clamped to 1..=1000).
    pub async fn audit(&self, query: &AuditQuery) -> ClientResult<AuditPage> {
        let pairs = query_pairs(vec![
            ("from", query.from.map(rfc3339)),
            ("to", query.to.map(rfc3339)),
            ("user", query.user.clone()),
            ("action", query.action.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
        ]);
        self.get_json(&["audit"], &pairs).await
    }
}
