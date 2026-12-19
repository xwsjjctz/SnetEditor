//! The client against a real in-process `snet_hmi` server on 127.0.0.1 (ephemeral port).
//! Synthetic registry and synthetic values only; nothing here touches the field network.

use chrono::{Duration as ChronoDuration, Utc};
use snet_client::model::{
    ActiveAlarmFilter, AlarmCounts, AlarmHistoryQuery, AuditQuery, EventQuery, HistoryQuery,
    PrincipalSource, TagId, TagQuery, TrendGroupRequest, TrendPen, UserPatch, ValueKind,
};
use snet_client::{LiveEvent, LiveSocket, SnetClient};
use snet_collect::{snapshot_tap, SnapshotTap, SnetSnapshotBatch};
use snet_hmi::{
    testing::{memory_pool, synthetic_registry},
    HmiConfig, HmiState,
};
use snet_protocol::{CurrentBlock, CurrentSample, PointAddress, RdbBlock, SnetDataBlock};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

const ADMIN: &str = "admin";
const ADMIN_PASSWORD: &str = "admin-password-1";
const WAIT: Duration = Duration::from_secs(5);

struct Server {
    url: String,
    tap: SnapshotTap,
    /// Keeps the modules alive for the whole test.
    _state: HmiState,
}

/// A loopback server with the synthetic registry and the first administrator.
async fn start() -> Server {
    let tap = snapshot_tap(64);
    let config = HmiConfig {
        bootstrap_admin: Some((ADMIN.into(), ADMIN_PASSWORD.into())),
        ..Default::default()
    };
    let state = HmiState::start_with_registry(
        config,
        memory_pool().await,
        synthetic_registry(),
        Some(&tap),
    )
    .await
    .expect("start the HMI backend");
    let app = axum::Router::new().nest("/api/v2", snet_hmi::router(state.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    Server {
        url: format!("http://{addr}"),
        tap,
        _state: state,
    }
}

/// One receiver batch with float values for the given packed indices of station 0.
fn float_batch(samples: &[(u16, f32)]) -> Arc<SnetSnapshotBatch> {
    Arc::new(SnetSnapshotBatch {
        connector_id: "rx-test".into(),
        sender: "127.0.0.1:1".into(),
        received_at: Utc::now(),
        stale_after_seconds: 30,
        history_interval_seconds: 60,
        block: SnetDataBlock::Rdb(RdbBlock::Current(CurrentBlock {
            station: 0,
            group: 0,
            chunk: 0,
            samples: samples
                .iter()
                .map(|&(index, value)| CurrentSample {
                    address: PointAddress {
                        station: 0,
                        packed_index: index,
                    },
                    raw: value.to_bits(),
                })
                .collect(),
        })),
    })
}

/// Poll `/live` until the tag has a value (the receiver tap is consumed in the background).
async fn wait_for_value(client: &SnetClient, tag: &str) -> snet_client::model::LiveItem {
    timeout(WAIT, async {
        loop {
            let live = client.live(&[tag]).await.expect("live");
            if let Some(item) = live.values.into_iter().next() {
                return item;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("value arrived in time")
}

async fn next_event(socket: &mut LiveSocket) -> LiveEvent {
    timeout(WAIT, socket.next_event())
        .await
        .expect("event in time")
        .expect("channel ok")
        .expect("channel open")
}

async fn logged_in(server: &Server) -> SnetClient {
    let client = SnetClient::new(&server.url).expect("client");
    client
        .login(ADMIN, ADMIN_PASSWORD)
        .await
        .expect("admin login");
    client
}

#[tokio::test]
async fn login_me_and_logout() {
    let server = start().await;
    let client = SnetClient::new(&server.url).expect("client");

    let refused = client.login(ADMIN, "wrong-password").await.unwrap_err();
    assert_eq!(refused.status(), Some(401));
    assert_eq!(refused.code(), Some("invalid_credentials"));
    assert!(client.token().is_none(), "a refused login keeps no token");

    let login = client.login(ADMIN, ADMIN_PASSWORD).await.expect("login");
    assert_eq!(login.user, ADMIN);
    assert!(login.capabilities.iter().any(|name| name == "user.admin"));
    assert_eq!(client.token().as_deref(), Some(login.token.as_str()));

    let me = client.me().await.expect("me");
    assert_eq!(me.user, ADMIN);
    assert_eq!(me.source, PrincipalSource::Session);
    assert!(me.has("point.write"));
    assert!(me.has("alarm.shelve"));

    let old_token = login.token.clone();
    client.logout().await.expect("logout");
    assert!(client.token().is_none());
    // The server no longer accepts the old token.
    client.set_token(Some(old_token));
    assert!(client.me().await.unwrap_err().is_unauthorized());
}

#[tokio::test]
async fn anonymous_loopback_viewer_reads_tags_and_live_values() {
    let server = start().await;
    // No token: a loopback server without a read token treats the caller as a viewer.
    let client = SnetClient::new(&server.url).expect("client");
    let me = client.me().await.expect("me");
    assert_eq!(me.source, PrincipalSource::LoopbackAnonymous);
    assert!(!me.has("point.write"));

    let page = client
        .tags(&TagQuery {
            text: Some("fv".into()),
            ..Default::default()
        })
        .await
        .expect("tags");
    assert_eq!(page.total, 1);
    let tag = &page.tags[0];
    assert_eq!(tag.name, "FV1001");
    assert_eq!(
        tag.id,
        TagId {
            station: 0,
            index: 10
        }
    );
    assert_eq!(tag.kind, ValueKind::Float);
    assert_eq!(tag.range, Some((0.0, 100.0)));
    assert_eq!(tag.unit.as_deref(), Some("%"));

    let by_name = client.tag("fv1001.av").await.expect("tag by name");
    assert_eq!(by_name.name, "FV1001");
    let missing = client.tag("NOPE").await.unwrap_err();
    assert_eq!(missing.status(), Some(404));
    assert_eq!(missing.code(), Some("not_found"));

    let before = client.live(&["FV1001", "NOPE"]).await.expect("live");
    assert!(before.values.is_empty());
    assert_eq!(before.unknown, vec!["NOPE".to_owned()]);
    assert_eq!(before.missing, vec!["FV1001".to_owned()]);

    server
        .tap
        .send(float_batch(&[(10, 12.5)]))
        .expect("feed the tap");
    let item = wait_for_value(&client, "FV1001").await;
    assert_eq!(item.tag, "FV1001");
    assert_eq!(item.live.value, 12.5);
    assert!(!item.live.stale);
    assert_eq!(item.live.source, "rx-test");
}

#[tokio::test]
async fn websocket_subscribe_snapshot_and_push() {
    let server = start().await;
    let client = SnetClient::new(&server.url).expect("client");
    server
        .tap
        .send(float_batch(&[(10, 1.5)]))
        .expect("feed the tap");
    wait_for_value(&client, "FV1001").await;

    let mut socket = client.connect_live().await.expect("connect");
    socket
        .subscribe(&["fv1001", "NOPE"])
        .await
        .expect("subscribe");
    assert_eq!(
        next_event(&mut socket).await,
        LiveEvent::Subscribed {
            tags: vec!["FV1001".into()],
            unknown: vec!["NOPE".into()],
        }
    );
    match next_event(&mut socket).await {
        LiveEvent::Values { snapshot, values } => {
            assert!(
                snapshot,
                "the first values after a subscribe are a snapshot"
            );
            assert_eq!(values.len(), 1);
            assert_eq!(values[0].tag, "FV1001");
            assert_eq!(values[0].live.value, 1.5);
        }
        other => panic!("expected a snapshot, got {other:?}"),
    }

    server
        .tap
        .send(float_batch(&[(10, 2.25)]))
        .expect("feed the tap");
    timeout(WAIT, async {
        loop {
            match next_event(&mut socket).await {
                LiveEvent::Values {
                    snapshot: false,
                    values,
                } if values.iter().any(|item| item.live.value == 2.25) => break,
                _ => continue,
            }
        }
    })
    .await
    .expect("the change was pushed");

    socket.unsubscribe(&["FV1001"]).await.expect("unsubscribe");
    assert!(matches!(
        next_event(&mut socket).await,
        LiveEvent::Unsubscribed { tags } if tags == ["FV1001"]
    ));
    socket.close().await.ok();
}

#[tokio::test]
async fn alarm_views_and_local_shelve() {
    let server = start().await;
    let client = logged_in(&server).await;

    let active = client
        .alarms_active(&ActiveAlarmFilter::default())
        .await
        .expect("active");
    assert_eq!(active.count, 0);
    assert!(active.alarms.is_empty());
    assert_eq!(active.counts, AlarmCounts::default());

    let config = client.alarm_config_all().await.expect("config");
    assert_eq!(config.count, 0);
    let point = client.alarm_config("FV1001").await.expect("point config");
    assert_eq!(point.tag, "FV1001");
    assert!(!point.enabled);

    let status = client.alarm_status().await.expect("status");
    assert_eq!(status.path, "auto");
    assert!(!status.controller_flag_decoded);

    let history = client
        .alarms_history(&AlarmHistoryQuery::default())
        .await
        .expect("history");
    assert_eq!(history.count, 0);

    let refused = client.ack_alarms(&[]).await.unwrap_err();
    assert_eq!(refused.status(), Some(400));

    let shelved = client
        .shelve_alarms("FV1001", 5, "client test")
        .await
        .expect("shelve");
    assert!(shelved.ok);
    assert_eq!(shelved.state.tag, "FV1001");
    assert_eq!(shelved.state.state, "shelved");
    assert!(shelved.state.until.is_some());
    assert_eq!(client.alarm_states().await.expect("states").count, 1);

    client
        .unshelve_alarms("FV1001", "test done")
        .await
        .expect("unshelve");
    assert_eq!(client.alarm_states().await.expect("states").count, 0);
}

#[tokio::test]
async fn operations_are_refused_without_a_writer_and_need_a_session() {
    let server = start().await;
    let client = logged_in(&server).await;

    let err = client
        .prepare_point_write("FV1001", 5.0, Some("client test"))
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(503));
    assert_eq!(err.code(), Some("writes_disabled"));

    // Without a session a write is refused, while reads of the operation log stay open.
    client.logout().await.expect("logout");
    let err = client
        .prepare_point_write("FV1001", 5.0, None)
        .await
        .unwrap_err();
    assert!(err.is_unauthorized() || err.status() == Some(403), "{err}");
    let recent = client.recent_operations(Some(10)).await.expect("recent");
    assert_eq!(recent.count, 0);
}

#[tokio::test]
async fn history_is_empty_without_samples_and_checks_tag_names() {
    let server = start().await;
    let client = logged_in(&server).await;
    let now = Utc::now();
    let history = client
        .history(&HistoryQuery {
            tags: vec!["FV1001".into()],
            from: Some(now - ChronoDuration::minutes(10)),
            to: Some(now),
            ..Default::default()
        })
        .await
        .expect("history");
    assert_eq!(history.source, "snet");
    assert_eq!(history.mode, "data");
    assert_eq!(history.fill, "gap");
    assert_eq!(history.series.len(), 1);
    assert_eq!(history.series[0].tag, "FV1001");
    assert!(history.series[0].points.is_empty());

    let err = client
        .history(&HistoryQuery {
            tags: vec!["NOPE".into()],
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(400));
}

#[tokio::test]
async fn users_need_a_session_and_user_admin() {
    let server = start().await;
    let anonymous = SnetClient::new(&server.url).expect("client");
    assert!(anonymous.users().await.unwrap_err().is_unauthorized());

    let client = logged_in(&server).await;
    let users = client.users().await.expect("users");
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].name, ADMIN);
    assert_eq!(users[0].roles, vec!["sysadmin", "useradmin"]);

    let created = client
        .create_user("viewer1", "viewer-password-1", &["viewer".into()])
        .await
        .expect("create");
    assert_eq!(created.roles, vec!["viewer"]);
    assert!(!created.disabled);

    let patched = client
        .update_user(
            "viewer1",
            &UserPatch {
                disabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("patch");
    assert!(patched.disabled);

    client.delete_user("viewer1").await.expect("delete");
    assert_eq!(client.users().await.expect("users").len(), 1);

    let audit = client
        .audit(&AuditQuery {
            limit: Some(50),
            ..Default::default()
        })
        .await
        .expect("audit");
    assert!(audit
        .entries
        .iter()
        .any(|entry| entry.action == "auth.login"));
    assert!(audit
        .entries
        .iter()
        .any(|entry| entry.action == "user.create" && entry.target.as_deref() == Some("viewer1")));
}

#[tokio::test]
async fn trend_groups_belong_to_the_session_user() {
    let server = start().await;
    let client = logged_in(&server).await;
    let created = client
        .create_trend_group(&TrendGroupRequest {
            name: Some("Test group".into()),
            pens: Some(vec![TrendPen {
                tag: "fv1001".into(),
                color: Some("#22c55e".into()),
                min: Some(0.0),
                max: Some(100.0),
            }]),
            span_seconds: Some(3600),
            shared: Some(false),
        })
        .await
        .expect("create group");
    assert!(created.mine);
    assert_eq!(created.pens[0].tag, "FV1001");
    assert_eq!(client.trend_groups().await.expect("groups").len(), 1);

    let renamed = client
        .update_trend_group(
            created.id,
            &TrendGroupRequest {
                name: Some("Renamed".into()),
                ..Default::default()
            },
        )
        .await
        .expect("rename");
    assert_eq!(renamed.name, "Renamed");
    assert_eq!(
        renamed.span_seconds,
        Some(3600),
        "unset fields keep their value"
    );

    client
        .delete_trend_group(created.id)
        .await
        .expect("delete group");
    assert!(client.trend_groups().await.expect("groups").is_empty());
}

#[tokio::test]
async fn project_only_routes_report_their_absence() {
    let server = start().await;
    let client = SnetClient::new(&server.url).expect("client");

    // The test server has no engineering project: no pictures, no vendor events.
    let list = client.pictures().await.expect("pictures");
    assert!(!list.available);
    assert!(list.pictures.is_empty());
    let missing = client.picture_model("MAIN", None).await.unwrap_err();
    assert_eq!(missing.status(), Some(404));

    let events = client.events(&EventQuery::default()).await.unwrap_err();
    assert_eq!(events.status(), Some(404));

    let faceplates = client
        .faceplates(&Default::default())
        .await
        .expect("faceplates");
    assert_eq!(faceplates.count, 0);
    let unknown = client.faceplate("S0_1_1").await.unwrap_err();
    assert_eq!(unknown.status(), Some(404));

    let state = client.picture_state("MAIN", None, &[]).await.unwrap_err();
    assert_eq!(state.status(), Some(404));
}
