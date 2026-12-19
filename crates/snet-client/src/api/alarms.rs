//! `/alarms/*`: the active list, history, configuration, engine status, tag states, and the
//! local acknowledge, shelve, suppress and out-of-service actions. Those actions take effect in
//! this system only; they are not sent to the controller.

use super::query_pairs;
use crate::client::SnetClient;
use crate::error::ClientResult;
use crate::model::{
    AckMany, AckOne, ActiveAlarmFilter, ActiveAlarms, AlarmConfigList, AlarmConfigPoint,
    AlarmHistory, AlarmHistoryQuery, AlarmStatus, ShelveRequest, StateChange, TagReasonRequest,
    TagStateList,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

#[derive(Serialize)]
struct AckBody<'a> {
    ids: &'a [u64],
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl SnetClient {
    /// `GET /alarms/active`: alarms that are raised or returned and not yet cleared. Shelved
    /// alarms are hidden unless `include_shelved` is set.
    pub async fn alarms_active(&self, filter: &ActiveAlarmFilter) -> ClientResult<ActiveAlarms> {
        let mut pairs = query_pairs(vec![
            ("tag", filter.tag.clone()),
            ("status", filter.status.clone()),
        ]);
        if filter.include_shelved {
            pairs.push(("include_shelved", "true".to_owned()));
        }
        self.get_json(&["alarms", "active"], &pairs).await
    }

    /// `GET /alarms/history`: the alarm event log, newest first.
    pub async fn alarms_history(&self, query: &AlarmHistoryQuery) -> ClientResult<AlarmHistory> {
        let pairs = query_pairs(vec![
            ("from", query.from.map(rfc3339)),
            ("to", query.to.map(rfc3339)),
            ("tag", query.tag.clone()),
            ("action", query.action.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
        ]);
        self.get_json(&["alarms", "history"], &pairs).await
    }

    /// `GET /alarms/config`: the alarm configuration of every point that has one.
    pub async fn alarm_config_all(&self) -> ClientResult<AlarmConfigList> {
        self.get_json(&["alarms", "config"], &[]).await
    }

    /// `GET /alarms/config?tag=`: the alarm configuration of one point (`enabled: false` when it
    /// has none).
    pub async fn alarm_config(&self, tag: &str) -> ClientResult<AlarmConfigPoint> {
        self.get_json(&["alarms", "config"], &[("tag", tag.to_owned())])
            .await
    }

    /// `GET /alarms/status`: how alarms are computed and what the engine sees.
    pub async fn alarm_status(&self) -> ClientResult<AlarmStatus> {
        self.get_json(&["alarms", "status"], &[]).await
    }

    /// `GET /alarms/states`: tags that are shelved, suppressed or out of service.
    pub async fn alarm_states(&self) -> ClientResult<TagStateList> {
        self.get_json(&["alarms", "states"], &[]).await
    }

    /// `POST /alarms/{id}/ack`. Needs `alarm.ack`. A shelved alarm is refused (`409`).
    pub async fn ack_alarm(&self, id: u64) -> ClientResult<AckOne> {
        let id = id.to_string();
        self.post_json(&["alarms", id.as_str(), "ack"], &serde_json::json!({}))
            .await
    }

    /// `POST /alarms/ack`: acknowledge several alarms with one audit record. Ids that cannot be
    /// acknowledged come back in `skipped`. At most 1000 ids; an empty list is `400`.
    pub async fn ack_alarms(&self, ids: &[u64]) -> ClientResult<AckMany> {
        self.post_json(&["alarms", "ack"], &AckBody { ids }).await
    }

    /// `POST /alarms/shelve`: hide a point's alarms for `minutes` (1 to 1440). Needs
    /// `alarm.shelve`.
    pub async fn shelve_alarms(
        &self,
        tag: &str,
        minutes: u32,
        reason: &str,
    ) -> ClientResult<StateChange> {
        self.post_json(
            &["alarms", "shelve"],
            &ShelveRequest {
                tag,
                minutes,
                reason,
            },
        )
        .await
    }

    /// `POST /alarms/unshelve`. Needs `alarm.shelve`.
    pub async fn unshelve_alarms(&self, tag: &str, reason: &str) -> ClientResult<StateChange> {
        self.post_json(&["alarms", "unshelve"], &TagReasonRequest { tag, reason })
            .await
    }

    /// `POST /alarms/suppress`: cut a point's alarms (the vendor station cuts them too). Needs
    /// `alarm.suppress`.
    pub async fn suppress_alarms(&self, tag: &str, reason: &str) -> ClientResult<StateChange> {
        self.post_json(&["alarms", "suppress"], &TagReasonRequest { tag, reason })
            .await
    }

    /// `POST /alarms/unsuppress`. Needs `alarm.suppress`.
    pub async fn unsuppress_alarms(&self, tag: &str, reason: &str) -> ClientResult<StateChange> {
        self.post_json(&["alarms", "unsuppress"], &TagReasonRequest { tag, reason })
            .await
    }

    /// `POST /alarms/out-of-service`: take a point out of service for alarms. Needs
    /// `alarm.suppress`.
    pub async fn out_of_service_alarms(
        &self,
        tag: &str,
        reason: &str,
    ) -> ClientResult<StateChange> {
        self.post_json(
            &["alarms", "out-of-service"],
            &TagReasonRequest { tag, reason },
        )
        .await
    }

    /// `POST /alarms/in-service`. Needs `alarm.suppress`.
    pub async fn in_service_alarms(&self, tag: &str, reason: &str) -> ClientResult<StateChange> {
        self.post_json(&["alarms", "in-service"], &TagReasonRequest { tag, reason })
            .await
    }
}
