//! `/faceplates` (read) and `/ops/*` (two-step operations).
//!
//! The two-step rule: a `prepare` call validates and stores the operation and writes nothing;
//! only `commit_operation` with the same id sends it. The server refuses a commit that comes
//! from another user, after the 60 s window, or a second time.

use super::query_pairs;
use crate::client::SnetClient;
use crate::error::ClientResult;
use crate::model::{
    CommitReport, FaceplateDetail, FaceplateList, FaceplateQuery, OpRequest, Prepared, RecentOps,
};
use serde::Serialize;

#[derive(Serialize)]
struct PointWriteBody<'a> {
    tag: &'a str,
    value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<&'a str>,
}

#[derive(Serialize)]
struct ForceBody<'a> {
    tag: &'a str,
    value: f64,
    seconds: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<&'a str>,
}

#[derive(Serialize)]
struct ReleaseBody<'a> {
    tag: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<&'a str>,
}

#[derive(Serialize)]
struct CommitBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    reenter: Option<f64>,
}

impl SnetClient {
    /// `GET /faceplates`: the operation panels the project defines. Read-only.
    pub async fn faceplates(&self, query: &FaceplateQuery) -> ClientResult<FaceplateList> {
        let pairs = query_pairs(vec![
            ("kind", query.kind.clone()),
            ("q", query.text.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
        ]);
        self.get_json(&["faceplates"], &pairs).await
    }

    /// `GET /faceplates/{key}`: pins with bindings and live values, and operations with their
    /// availability. `404` for an unknown key.
    pub async fn faceplate(&self, key: &str) -> ClientResult<FaceplateDetail> {
        self.get_json(&["faceplates", key], &[]).await
    }

    /// `POST /ops/prepare`: validate a draft (usually from a picture action or a faceplate) and
    /// store it as pending. Writes nothing. Refusals: `403` missing capability, `400` value out of
    /// range, `503` `writes_disabled` when the server has no writer.
    pub async fn prepare_operation(&self, request: &OpRequest) -> ClientResult<Prepared> {
        self.post_json(&["ops", "prepare"], request).await
    }

    /// `POST /ops/point-write`: prepare a single-point write (needs `point.write`). Integer points
    /// accept whole numbers only.
    pub async fn prepare_point_write(
        &self,
        tag: &str,
        value: f64,
        origin: Option<&str>,
    ) -> ClientResult<Prepared> {
        self.post_json(
            &["ops", "point-write"],
            &PointWriteBody { tag, value, origin },
        )
        .await
    }

    /// `POST /ops/force`: prepare a force for `seconds` (needs `point.force`; at most 3600 s).
    pub async fn prepare_force(
        &self,
        tag: &str,
        value: f64,
        seconds: u32,
        origin: Option<&str>,
    ) -> ClientResult<Prepared> {
        self.post_json(
            &["ops", "force"],
            &ForceBody {
                tag,
                value,
                seconds,
                origin,
            },
        )
        .await
    }

    /// `POST /ops/release`: prepare the release of a force (needs `point.force`).
    pub async fn prepare_release(&self, tag: &str, origin: Option<&str>) -> ClientResult<Prepared> {
        self.post_json(&["ops", "release"], &ReleaseBody { tag, origin })
            .await
    }

    /// `POST /ops/{op_id}/commit`: send a prepared operation. For `reenter` operations pass the
    /// value typed a second time; it must equal the prepared value (three misses cancel it).
    ///
    /// On a failed write the error is `502` `write_failed`; [`crate::ClientError::commit_report`]
    /// then gives the step-by-step report.
    pub async fn commit_operation(
        &self,
        op_id: &str,
        reenter: Option<f64>,
    ) -> ClientResult<CommitReport> {
        self.post_json(&["ops", op_id, "commit"], &CommitBody { reenter })
            .await
    }

    /// `GET /ops/recent`: the operation log, newest first (at most 500).
    pub async fn recent_operations(&self, limit: Option<usize>) -> ClientResult<RecentOps> {
        let pairs = query_pairs(vec![("limit", limit.map(|n| n.to_string()))]);
        self.get_json(&["ops", "recent"], &pairs).await
    }
}
