//! Session-only offline project API. The caller never supplies a filesystem path.
use crate::{
    core::{ApiError, AuditEntry, Capability, Principal},
    HmiState,
};
use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use snet_engineering::{
    algorithms::sim::SimForm,
    service::{Change, Workspace},
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(300);
struct Preview {
    id: Uuid,
    created: Instant,
    request: Value,
    batch: Option<snet_engineering::batch::Prepared>,
    digest: ring::digest::Digest,
}

struct Jobs {
    index: Arc<snet_engineering::index::IndexCache>,
    slots: Arc<Semaphore>,
    pending: Mutex<HashMap<String, Preview>>,
}

type Reply = Result<Json<Value>, ApiError>;

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/{resource}", get(inspect).post(device))
        .route("/history-analysis", post(history_analysis))
        .route("/simulation", post(simulate))
        .route("/preview", post(preview))
        .route("/copies", post(export))
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(Extension(Arc::new(Jobs {
            index: Arc::default(),
            slots: Arc::new(Semaphore::new(2)),
            pending: Mutex::default(),
        })))
}

fn workspace(state: &HmiState, user: &Principal) -> Result<Workspace, ApiError> {
    user.require_session()?;
    user.require(Capability::Engineering)?;
    Ok(Workspace {
        root: state
            .config()
            .project
            .clone()
            .ok_or_else(|| ApiError::not_found("no project configured"))?,
        system: state
            .config()
            .system_dir
            .clone()
            .or_else(snet_engineering::algorithms::model::default_system_dir),
    })
}

impl Jobs {
    async fn run<F, T>(&self, work: F) -> Result<T, ApiError>
    where
        F: FnOnce() -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::conflict("engineering service busy"))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(|_| ApiError::internal("engineering task failed"))?
        .map_err(ApiError::bad_request)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    tag: Option<String>,
    kind: Option<String>,
    station: Option<String>,
    pou: Option<String>,
    picture: Option<String>,
}

async fn inspect(
    State(state): State<HmiState>,
    user: Principal,
    Extension(jobs): Extension<Arc<Jobs>>,
    Path(resource): Path<String>,
    Query(q): Query<Selection>,
) -> Reply {
    let ws = workspace(&state, &user)?;
    if resource == "capture-summary" {
        let file = capture_file(&state)?;
        return jobs
            .run(move || snet_engineering::observations::summary(&file))
            .await
            .map(Json);
    }
    if resource == "project-diff" {
        let baseline = state
            .config()
            .engineering_baseline
            .clone()
            .ok_or_else(|| ApiError::not_found("no engineering baseline configured"))?;
        return jobs
            .run(move || {
                snet_engineering::comparison::compare(&baseline, &ws.root, ws.system.as_deref())
            })
            .await
            .map(Json);
    }
    if matches!(
        resource.as_str(),
        "index" | "trace" | "audit" | "picture-find"
    ) {
        let station = q
            .station
            .as_deref()
            .map(|n| {
                n.parse::<u8>()
                    .ok()
                    .filter(|s| *s <= 62)
                    .ok_or_else(|| ApiError::bad_request("station must be 0..62"))
            })
            .transpose()?;
        let cache = jobs.index.clone();
        return jobs
            .run(move || {
                let index = cache.get(&ws.root, ws.system.as_deref())?;
                let tag = q.tag.as_deref().unwrap_or_default();
                match resource.as_str() {
                    "index" => Ok(index.summary()),
                    "trace" => index.trace(tag, station),
                    "audit" => index.audit(q.kind.as_deref(), station),
                    _ => index.picture_report(
                        &ws.root,
                        tag,
                        station,
                        q.picture.as_deref(),
                        q.picture.is_some(),
                    ),
                }
            })
            .await
            .map(Json);
    }
    if !matches!(
        resource.as_str(),
        "projects" | "checks" | "points" | "hardware" | "pictures" | "history" | "programs" | "fbd"
    ) {
        return Err(ApiError::not_found("unknown engineering resource"));
    }
    jobs.run(move || ws.inspect(&resource, q.station.as_deref(), q.pou.as_deref()))
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Simulation {
    station: String,
    form: SimForm,
}

async fn simulate(
    State(state): State<HmiState>,
    user: Principal,
    Extension(jobs): Extension<Arc<Jobs>>,
    Json(req): Json<Simulation>,
) -> Reply {
    let ws = workspace(&state, &user)?;
    jobs.run(move || ws.simulate(&req.station, &req.form))
        .await
        .map(Json)
}

fn parse(request: Value) -> Result<Change, String> {
    serde_json::from_value(request).map_err(|e| e.to_string())
}

fn digest(report: &Value) -> ring::digest::Digest {
    ring::digest::digest(&ring::digest::SHA256, report.to_string().as_bytes())
}

// The picture preview lists filenames and catalog changes. Object properties,
// event records and DTX data can change without changing that list.
fn picture_source(ws: &Workspace) -> Result<ring::digest::Digest, String> {
    let (_, dir) = snet_engineering::picture_admin::work::pic_dir(&ws.root)?;
    let files = snet_protocol::project_mapping::manifest(&dir)
        .map_err(|_| "cannot verify picture source")?;
    let bytes = serde_json::to_vec(&files).map_err(|_| "cannot encode picture manifest")?;
    Ok(ring::digest::digest(&ring::digest::SHA256, &bytes))
}

fn review(ws: &Workspace, change: Change) -> Result<(Value, ring::digest::Digest), String> {
    if matches!(change, Change::Pictures { .. }) {
        let before = picture_source(ws)?;
        let report = ws.change(change, None)?;
        if picture_source(ws)?.as_ref() != before.as_ref() {
            return Err("picture source changed, preview again".into());
        }
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash.update(before.as_ref());
        hash.update(digest(&report).as_ref());
        Ok((report, hash.finish()))
    } else {
        let report = ws.change(change, None)?;
        let hash = digest(&report);
        Ok((report, hash))
    }
}

async fn preview(
    State(state): State<HmiState>,
    user: Principal,
    Extension(jobs): Extension<Arc<Jobs>>,
    Json(request): Json<Value>,
) -> Reply {
    let ws = workspace(&state, &user)?;
    let change = parse(request.clone()).map_err(ApiError::bad_request)?;
    let enabled = state.config().engineering_exports.is_some();
    let (report, hash, batch) = jobs
        .run(move || {
            // Generated IDs and timestamps can vary on replay. Keep the exact
            // verified package for one confirmation, with the usual expiry.
            let (report, batch) = match change {
                Change::Batch { steps, old_tags } if enabled => {
                    let prepared = snet_engineering::batch::prepare(&ws, steps, old_tags)?;
                    let report = prepared.report.clone();
                    (report, Some(prepared))
                }
                other => {
                    let (report, hash) = review(&ws, other)?;
                    return Ok((report, hash, None));
                }
            };
            let hash = digest(&report);
            Ok((report, hash, batch))
        })
        .await?;
    let id = Uuid::new_v4();
    let owner = user.user.clone();
    let mut pending = jobs.pending.lock().await;
    let previous = pending.insert(
        user.user,
        Preview {
            id,
            created: Instant::now(),
            request,
            batch,
            digest: hash,
        },
    );
    drop(pending);
    if let Some(old) = previous {
        tokio::task::spawn_blocking(move || drop(old));
    }
    let weak = Arc::downgrade(&jobs);
    tokio::spawn(async move {
        tokio::time::sleep(TTL).await;
        if let Some(jobs) = weak.upgrade() {
            let mut pending = jobs.pending.lock().await;
            if pending.get(&owner).is_some_and(|p| p.id == id) {
                let expired = pending.remove(&owner);
                drop(pending);
                tokio::task::spawn_blocking(move || drop(expired));
            }
        }
    });
    Ok(Json(
        json!({"preview_id":id,"export_enabled":enabled && report.get("export_blocked")!=Some(&Value::Bool(true)),"report":report,"verified_against_vendor":false}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    preview_id: Uuid,
    confirm: bool,
}

async fn export(
    State(state): State<HmiState>,
    user: Principal,
    Extension(jobs): Extension<Arc<Jobs>>,
    Json(req): Json<Export>,
) -> Reply {
    let ws = workspace(&state, &user)?;
    let dir = state
        .config()
        .engineering_exports
        .clone()
        .ok_or_else(|| ApiError::writes_disabled("engineering exports disabled"))?;
    if !req.confirm {
        return Err(ApiError::bad_request("confirmation required"));
    }
    let preview = {
        use std::collections::hash_map::Entry;
        match jobs.pending.lock().await.entry(user.user.clone()) {
            Entry::Occupied(entry)
                if entry.get().id == req.preview_id && entry.get().created.elapsed() < TTL =>
            {
                entry.remove()
            }
            _ => return Err(ApiError::conflict("missing or expired preview")),
        }
    };
    let id = Uuid::new_v4();
    let mut audit = AuditEntry {
        at: chrono::Utc::now(),
        user: user.user,
        action: "engineering.copy".into(),
        target: Some(id.to_string()),
        detail: json!({"kind":preview.request["kind"],"preview_id":preview.id}),
        result: "started".into(),
    };
    state.audit().record(audit.clone()).await?;
    // Finish and audit the offline job even if the browser disconnects.
    tokio::spawn(async move {
        let result = jobs
            .run(move || {
                let root = ws.root.canonicalize().map_err(|_| "project unavailable")?;
                let parent = dir
                    .canonicalize()
                    .map_err(|_| "export directory unavailable")?;
                if !parent.is_dir() || parent.starts_with(&root) {
                    return Err("invalid export directory".into());
                }
                let target = parent.join(id.to_string());
                if let Some(batch) = preview.batch {
                    if digest(&batch.report).as_ref() != preview.digest.as_ref() {
                        return Err("preview changed, preview again".into());
                    }
                    batch.publish(&target)?;
                    return Ok(batch.report);
                }
                let (_, current) = review(&ws, parse(preview.request.clone())?)?;
                if current.as_ref() != preview.digest.as_ref() {
                    return Err("preview changed, preview again".into());
                }
                ws.change(parse(preview.request)?, Some(&target))
            })
            .await;
        audit.at = chrono::Utc::now();
        audit.result = match &result {
            Ok(value) if value["verification"]["status"] == "fail" => "failed",
            Ok(_) => "ok",
            Err(_) => "failed",
        }
        .into();
        state.audit().record(audit).await?;
        let mut value = result?;
        // Preserve the original edit report, including array-shaped station plans.
        let verification = &value["verification"];
        let mut response =
            json!({"copy_id":id,"verification":verification,"verified_against_vendor":false});
        response["report"] = if value["kind"] == "batch" {
            value
        } else {
            value["result"].take()
        };
        Ok(Json(response))
    })
    .await
    .map_err(|_| ApiError::internal("export task failed"))?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryRequest {
    mode: String,
    #[serde(default)]
    points: Vec<String>,
    station: Option<u8>,
    module: Option<u8>,
    data: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
    last: Option<String>,
    days: Option<u32>,
}

async fn history_analysis(
    State(state): State<HmiState>,
    user: Principal,
    Extension(jobs): Extension<Arc<Jobs>>,
    Json(req): Json<HistoryRequest>,
) -> Reply {
    let ws = workspace(&state, &user)?;
    let cache = jobs.index.clone();
    jobs.run(move || {
        let index = cache.get(&ws.root, ws.system.as_deref())?;
        let options = snet_engineering::history_analysis::Options {
            mode: req.mode,
            station: req.station,
            data: req.data,
            from: req.from,
            to: req.to,
            days: req.days,
            last: req.last,
            ..Default::default()
        };
        index.history(&ws.root, &req.points, req.module, options)
    })
    .await
    .map(Json)
}

fn capture_file(state: &HmiState) -> Result<std::path::PathBuf, ApiError> {
    state
        .config()
        .engineering_capture
        .clone()
        .ok_or_else(|| ApiError::not_found("no engineering capture configured"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceRequest {
    station: Option<u8>,
    tag: Option<String>,
    #[serde(default)]
    points: Vec<String>,
    data: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
    last: Option<String>,
    #[serde(default)]
    use_capture: bool,
}

async fn device(
    State(state): State<HmiState>,
    user: Principal,
    Extension(jobs): Extension<Arc<Jobs>>,
    Path(resource): Path<String>,
    Json(req): Json<DeviceRequest>,
) -> Reply {
    let ws = workspace(&state, &user)?;
    if !matches!(
        resource.as_str(),
        "project-snapshot" | "history-plot" | "pid-analysis" | "motor-diagnosis"
    ) {
        return Err(ApiError::not_found("unknown engineering resource"));
    }
    if req.station.is_some_and(|s| s > 62) || req.points.len() > 4096 {
        return Err(ApiError::bad_request(
            "station must be 0..62, maximum 4096 point filters",
        ));
    }
    let by_tag = matches!(resource.as_str(), "pid-analysis" | "motor-diagnosis");
    if by_tag != req.tag.is_some()
        || (by_tag && !req.points.is_empty())
        || (req.use_capture && resource != "motor-diagnosis")
        || (resource == "project-snapshot"
            && (req.data.is_some() || req.from.is_some() || req.to.is_some() || req.last.is_some()))
    {
        return Err(ApiError::bad_request("incompatible diagnostic parameters"));
    }
    let capture = req.use_capture.then(|| capture_file(&state)).transpose()?;
    let cache = jobs.index.clone();
    jobs.run(move || {
        let index = cache.get(&ws.root, ws.system.as_deref())?;
        let options = snet_engineering::history_analysis::Options {
            station: req.station,
            data: req.data,
            from: req.from,
            to: req.to,
            last: req
                .last
                .or_else(|| req.from.is_none().then(|| "30m".into())),
            ..Default::default()
        };
        let tag = req.tag.as_deref().unwrap_or_default();
        match resource.as_str() {
            "project-snapshot" => index.snapshot(&ws.root, &req.points, req.station),
            "history-plot" => index.plot(&ws.root, &req.points, &options),
            "pid-analysis" => index.pid(&ws.root, tag, &options),
            _ => index.motor(&ws.root, tag, &options, capture.as_deref()),
        }
    })
    .await
    .map(Json)
}
