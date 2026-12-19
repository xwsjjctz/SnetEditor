//! Helpers for tests (unit and integration): an in-memory database and synthetic tags.
//! Synthetic data only — never put field tags, addresses or project names here.

use crate::core::{
    ApiError, Authenticator, BoxFuture, Capability, IoLink, Principal, PrincipalSource, Tag, TagId,
    TagRegistry, ValueKind,
};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use std::collections::BTreeSet;

/// Test authenticator: every request is the given principal, whatever the token. Plug it in via
/// `HmiConfig::authenticator_override`. A request with the bearer `deny` is rejected (to test
/// unauthenticated paths).
pub struct FixedPrincipal(pub Principal);

impl FixedPrincipal {
    /// A logged-in session user with exactly these capabilities.
    pub fn session(user: &str, capabilities: &[Capability]) -> Self {
        Self(Principal {
            user: user.into(),
            user_id: Some(1),
            roles: vec!["test".into()],
            capabilities: capabilities.iter().copied().collect::<BTreeSet<_>>(),
            source: PrincipalSource::Session,
        })
    }
}

impl Authenticator for FixedPrincipal {
    fn authenticate<'a>(
        &'a self,
        bearer: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Principal, ApiError>> {
        Box::pin(async move {
            if bearer == Some("deny") {
                Err(ApiError::unauthorized("denied by test authenticator"))
            } else {
                Ok(self.0.clone())
            }
        })
    }
}

/// A private in-memory SQLite database (one connection, so every query sees the same data).
pub async fn memory_pool() -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory sqlite")
}

/// A float point with a range, an int (digital) point and a point without I/O.
pub fn synthetic_registry() -> TagRegistry {
    TagRegistry::new(vec![
        Tag {
            id: TagId {
                station: 0,
                index: 10,
            },
            name: "FV1001".into(),
            comment: Some("示例：进料阀".into()),
            unit: Some("%".into()),
            kind: ValueKind::Float,
            range: Some((0.0, 100.0)),
            io: Some(IoLink {
                slot: 0,
                channel: 3,
            }),
            group: Some("G1".into()),
            info_id: 0x0120_000A,
            alarm: None,
        },
        Tag {
            id: TagId {
                station: 0,
                index: 11,
            },
            name: "P1001_Y".into(),
            comment: Some("示例：泵运行".into()),
            unit: None,
            kind: ValueKind::Int,
            range: None,
            io: Some(IoLink {
                slot: 8,
                channel: 0,
            }),
            group: Some("G1".into()),
            info_id: 0x0160_000B,
            alarm: None,
        },
        Tag {
            id: TagId {
                station: 0,
                index: 12,
            },
            name: "TI1001".into(),
            comment: Some("示例：罐温度".into()),
            unit: Some("℃".into()),
            kind: ValueKind::Float,
            range: Some((0.0, 150.0)),
            io: None,
            group: None,
            info_id: 0x0120_000C,
            alarm: None,
        },
    ])
}
