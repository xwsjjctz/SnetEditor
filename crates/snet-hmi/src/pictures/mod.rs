//! Picture project, picture models for the renderer, dynamic-state evaluation and action
//! resolution to operation drafts; `/pictures/*`.
//!
//! * `GET /pictures` — the picture project: startup picture, main pictures and popups.
//! * `GET /pictures/{name}` — render model (JSON) with an `ETag`; honours `If-None-Match`.
//! * `GET /pictures/{name}/state?lang=&point=NAME.ATTR=VALUE` — every dynamic link evaluated
//!   with the live values.
//! * `POST /pictures/{name}/objects/{id}/resolve` `{"event": …}` — the event's actions as
//!   operation drafts; nothing is executed.
//!
//! Read-only: pictures are only read from the project folder, nothing is sent anywhere.
//! See `docs/hmi-backend-design.md` §9.

mod eval;
mod files;
use snet_engineering::picture_scene::json;
mod model;
mod resolve;

use crate::core::{ApiError, Capability, LiveSource, Principal, SymbolResolver, TagRegistry};
use crate::{HmiConfig, HmiState};
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use eval::{evaluate_link, LiveItems, Outcome};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// A parsed picture with its serialised render model and evaluation plan.
pub struct CachedPicture {
    pub name: String,
    stamps: [files::Stamp; 2],
    pub etag: String,
    /// The render model, serialised once.
    pub body: Vec<u8>,
    picture: snet_protocol::picture::Picture,
    plan: model::Plan,
}

pub struct PictureService {
    registry: Arc<TagRegistry>,
    live: Arc<dyn LiveSource>,
    symbols: Arc<dyn SymbolResolver>,
    /// The `DataNN/pic` folder; `None` without a project (or without pictures in it).
    dir: Option<PathBuf>,
    catalog: Mutex<Option<Arc<files::Catalog>>>,
    cache: Mutex<HashMap<String, Arc<CachedPicture>>>,
}

impl PictureService {
    pub async fn start(
        config: &HmiConfig,
        registry: Arc<TagRegistry>,
        live: Arc<dyn LiveSource>,
        symbols: Arc<dyn SymbolResolver>,
    ) -> anyhow::Result<Arc<Self>> {
        let dir = config.project.as_deref().and_then(files::find_pic_dir);
        Ok(Arc::new(Self {
            registry,
            live,
            symbols,
            dir,
            catalog: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
        }))
    }

    /// Whether the project has a picture folder.
    pub fn available(&self) -> bool {
        self.dir.is_some()
    }

    fn catalog(&self) -> Result<Option<Arc<files::Catalog>>, ApiError> {
        let Some(dir) = &self.dir else {
            return Ok(None);
        };
        let stamps = [
            files::stamp(&dir.join("PicGroup.cfg")),
            files::stamp(&dir.join("PicProject.cfg")),
        ];
        let mut slot = self.catalog.lock().expect("catalog lock");
        if let Some(catalog) = slot.as_ref().filter(|catalog| catalog.stamps == stamps) {
            return Ok(Some(catalog.clone()));
        }
        let catalog = Arc::new(
            files::load_catalog(dir)
                .map_err(|e| ApiError::internal(format!("reading the picture project: {e:#}")))?,
        );
        *slot = Some(catalog.clone());
        Ok(Some(catalog))
    }

    fn known_picture(&self, name: &str) -> bool {
        self.catalog().ok().flatten().is_some_and(|catalog| {
            catalog
                .groups
                .iter()
                .flat_map(|group| group.pictures.iter())
                .any(|entry| entry.name.eq_ignore_ascii_case(name))
        })
    }

    /// `GET /pictures`.
    pub fn list(&self) -> Result<Value, ApiError> {
        let (Some(dir), Some(catalog)) = (&self.dir, self.catalog()?) else {
            return Ok(json!({
                "available": false,
                "startup": null,
                "second": null,
                "order": [],
                "pictures": [],
            }));
        };
        let mut pictures = Vec::new();
        for group in &catalog.groups {
            for entry in &group.pictures {
                pictures.push(json!({
                    "name": entry.name,
                    "group": group.name,
                    "group_index": group.index,
                    "kind": match entry.kind {
                        Some(0) => json!("main"),
                        Some(1) => json!("popup"),
                        Some(other) => json!(other),
                        None => Value::Null,
                    },
                    "width": entry.width,
                    "height": entry.height,
                    "id": entry.id,
                    "serial": entry.serial,
                    "file": files::valid_picture_name(&entry.name)
                        && dir.join(format!("{}.pic", entry.name)).is_file(),
                }));
            }
        }
        Ok(json!({
            "available": true,
            "startup": catalog.project.startup_picture,
            "second": catalog.project.second_picture,
            "order": catalog.project.order,
            "pictures": pictures,
        }))
    }

    /// The parsed picture and its model, from the cache while the files are unchanged.
    pub fn picture(&self, name: &str) -> Result<Arc<CachedPicture>, ApiError> {
        let Some(dir) = &self.dir else {
            return Err(ApiError::not_found("the project has no picture folder"));
        };
        if !files::valid_picture_name(name) {
            return Err(ApiError::bad_request("invalid picture name"));
        }
        let pic_path = dir.join(format!("{name}.pic"));
        let stamps = [
            files::stamp(&pic_path),
            files::stamp(&dir.join(format!("{name}.dtx"))),
        ];
        let key = name.to_lowercase();
        if stamps[0].is_none() {
            self.cache.lock().expect("cache lock").remove(&key);
            return Err(ApiError::not_found(format!("picture {name} not found")));
        }
        if let Some(cached) = self
            .cache
            .lock()
            .expect("cache lock")
            .get(&key)
            .filter(|cached| cached.stamps == stamps)
        {
            return Ok(cached.clone());
        }
        let loaded = files::load_picture(dir, name, self.registry.len() as u64)
            .map_err(|e| ApiError::internal(format!("picture {name} could not be read: {e:#}")))?;
        let (model, plan) = model::build(
            name,
            &loaded.etag,
            &loaded.picture,
            &loaded.dtx,
            &self.registry,
            loaded.warnings,
        );
        let cached = Arc::new(CachedPicture {
            name: name.to_owned(),
            stamps: loaded.stamps,
            etag: loaded.etag,
            body: serde_json::to_vec(&model)
                .map_err(|e| ApiError::internal(format!("serialising the model: {e}")))?,
            picture: loaded.picture,
            plan,
        });
        self.cache
            .lock()
            .expect("cache lock")
            .insert(key, cached.clone());
        Ok(cached)
    }

    /// `GET /pictures/{name}/state`: every dynamic link (and widget value) evaluated now.
    pub fn state(&self, name: &str, overrides: &HashMap<String, f64>) -> Result<Value, ApiError> {
        let cached = self.picture(name)?;
        let items = LiveItems::new(
            &self.registry,
            self.live.as_ref(),
            self.symbols.as_ref(),
            overrides,
        );
        let mut values = Map::new();
        for planned in &cached.plan.links {
            let outcome = evaluate_link(
                &planned.link,
                &planned.compiled,
                planned.instance.as_deref(),
                planned.prop_type,
                &items,
            );
            values.insert(planned.key.clone(), outcome.to_json());
        }
        let mut stale: BTreeSet<String> = BTreeSet::new();
        for widget in &cached.plan.widgets {
            let outcome = match widget.tag {
                None => Outcome::Unsupported("the widget's point is not in this project".into()),
                Some(id) => match self.live.get(id) {
                    Some(live) => {
                        if live.stale {
                            if let Some(tag) = self.registry.get(id) {
                                stale.insert(tag.name.clone());
                            }
                        }
                        Outcome::Number(live.value)
                    }
                    None => Outcome::Unavailable("no live value yet".into()),
                },
            };
            values.insert(widget.key.clone(), outcome.to_json());
        }
        stale.extend(items.stale_tags());
        Ok(json!({
            "picture": cached.name,
            "etag": cached.etag,
            "values": values,
            "stale_tags": stale,
            "notes": [
                "QS is the raw quality word and AS is not mapped: their bit meanings are unconfirmed",
                "{\"unsupported\": reason} cannot be computed here; {\"unavailable\": reason} lacks a live value",
            ],
        }))
    }

    /// `POST /pictures/{name}/objects/{id}/resolve`: operation drafts, nothing executed.
    pub fn resolve(&self, name: &str, object_id: &str, request: &Value) -> Result<Value, ApiError> {
        let cached = self.picture(name)?;
        let entry = cached.plan.objects.get(object_id).ok_or_else(|| {
            ApiError::not_found(format!("object {object_id} not found in {name}"))
        })?;
        let object = model::object_at(&cached.picture, &entry.path)
            .ok_or_else(|| ApiError::internal("object path out of range"))?;
        let events = object.typed_events();
        let selector = request
            .get("event")
            .ok_or_else(|| ApiError::bad_request("the body needs an `event`"))?;
        let event = resolve::select_event(&events, selector).map_err(ApiError::bad_request)?;
        let known = |picture: &str| self.known_picture(picture);
        let ctx = resolve::ResolveCtx {
            registry: &self.registry,
            live: self.live.as_ref(),
            symbols: self.symbols.as_ref(),
            picture: &cached.name,
            object: object_id,
            instance: entry.instance.as_deref(),
            known_picture: &known,
        };
        Ok(ctx.resolve_event(event))
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'+' => out.push(b' '),
            b'%' if bytes.len() >= at + 3 => {
                let hex = std::str::from_utf8(&bytes[at + 1..at + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        at += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `?lang=en|cn` (sets `CN_En.AV` to 1 / 0) and repeated `?point=TAG.ATTR=VALUE` overrides,
/// keyed by the upper-cased `TAG.ATTR`.
pub fn parse_overrides(query: Option<&str>) -> Result<HashMap<String, f64>, ApiError> {
    let mut overrides = HashMap::new();
    let mut points = Vec::new();
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(value);
        match key {
            "lang" => {
                let language = match value.to_ascii_lowercase().as_str() {
                    "" => continue,
                    "en" | "english" | "1" => 1.0,
                    "cn" | "zh" | "zh-cn" | "chinese" | "0" => 0.0,
                    other => {
                        return Err(ApiError::bad_request(format!(
                            "unknown lang {other}: use cn or en"
                        )))
                    }
                };
                overrides.insert("CN_EN.AV".to_owned(), language);
            }
            "point" => points.push(value),
            _ => {}
        }
    }
    for point in points {
        let (name, value) = point
            .split_once('=')
            .ok_or_else(|| ApiError::bad_request("point must be TAG.ATTR=VALUE"))?;
        let value: f64 = value
            .trim()
            .parse()
            .map_err(|_| ApiError::bad_request(format!("point value `{value}` is not a number")))?;
        let name = name.trim().to_uppercase();
        let name = if name.contains('.') {
            name
        } else {
            format!("{name}.AV")
        };
        overrides.insert(name, value);
    }
    Ok(overrides)
}

fn etag_matches(header: Option<&HeaderValue>, etag: &str) -> bool {
    let Some(header) = header.and_then(|value| value.to_str().ok()) else {
        return false;
    };
    header.split(',').map(str::trim).any(|candidate| {
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

async fn list_pictures(
    State(state): State<HmiState>,
    principal: Principal,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    state.pictures().list().map(Json)
}

async fn picture_model(
    State(state): State<HmiState>,
    principal: Principal,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    principal.require(Capability::View)?;
    let cached = state.pictures().picture(&name)?;
    let etag = HeaderValue::from_str(&cached.etag)
        .map_err(|_| ApiError::internal("etag is not a header value"))?;
    let mut response_headers = HeaderMap::new();
    response_headers.insert(header::ETAG, etag);
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if etag_matches(headers.get(header::IF_NONE_MATCH), &cached.etag) {
        return Ok((StatusCode::NOT_MODIFIED, response_headers).into_response());
    }
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok((StatusCode::OK, response_headers, cached.body.clone()).into_response())
}

async fn picture_state(
    State(state): State<HmiState>,
    principal: Principal,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let overrides = parse_overrides(query.as_deref())?;
    state.pictures().state(&name, &overrides).map(Json)
}

async fn resolve_event(
    State(state): State<HmiState>,
    principal: Principal,
    Path((name, object)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let request: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("body is not JSON: {e}")))?;
    state.pictures().resolve(&name, &object, &request).map(Json)
}

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/pictures", get(list_pictures))
        .route("/pictures/{name}", get(picture_model))
        .route("/pictures/{name}/state", get(picture_state))
        .route("/pictures/{name}/objects/{id}/resolve", post(resolve_event))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%3Db+c"), "a=b c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%41"), "%zzA");
        assert_eq!(percent_decode("%E6%B6%B2"), "\u{6db2}");
    }

    #[test]
    fn overrides_from_the_query() {
        let overrides =
            parse_overrides(Some("lang=en&point=fv1001.av%3D2.5&point=X%3D1&other=1")).unwrap();
        assert_eq!(overrides["CN_EN.AV"], 1.0);
        assert_eq!(overrides["FV1001.AV"], 2.5);
        assert_eq!(overrides["X.AV"], 1.0);
        assert!(parse_overrides(None).unwrap().is_empty());
        // An explicit point wins over `lang`.
        let both = parse_overrides(Some("point=CN_En.AV%3D0&lang=en")).unwrap();
        assert_eq!(both["CN_EN.AV"], 0.0);
        assert_eq!(parse_overrides(Some("lang=de")).unwrap_err().status, 400);
        assert_eq!(parse_overrides(Some("point=X")).unwrap_err().status, 400);
    }

    #[test]
    fn if_none_match_forms() {
        let header = |text: &'static str| HeaderValue::from_static(text);
        assert!(etag_matches(Some(&header("\"a\"")), "\"a\""));
        assert!(etag_matches(Some(&header("W/\"a\"")), "\"a\""));
        assert!(etag_matches(Some(&header("\"b\", \"a\"")), "\"a\""));
        assert!(etag_matches(Some(&header("*")), "\"a\""));
        assert!(!etag_matches(Some(&header("\"b\"")), "\"a\""));
        assert!(!etag_matches(None, "\"a\""));
    }

    #[test]
    fn pin_symbols() {
        use eval::looks_like_pin_symbol as pin;
        assert!(pin("S0_B_9"));
        assert!(pin("S1_2_1"));
        assert!(pin("S01_4_C"));
        assert!(!pin("S0"));
        assert!(!pin("S_B_9"));
        assert!(!pin("SV1001"));
        assert!(!pin("FV1001"));
        assert!(!pin("S0_"));
    }
}
