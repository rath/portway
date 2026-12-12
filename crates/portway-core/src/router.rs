//! Which upstream a request goes to.
//!
//! Three selectors, tried in this order:
//!
//! - **Mounts.** A named upstream answers under `/<name>/`: the segment is
//!   removed and the rest of the path goes upstream unchanged. This is how a
//!   vendor's own client reaches that vendor's API through one listener, with
//!   nothing but its base URL set — bodies are not read to choose, so a
//!   bodiless catalog or health request routes like any other.
//! - **Single upstream.** Everything goes to the one upstream, as is.
//! - **Models.** Outside every mount, the JSON `model` field picks the
//!   upstream registered under that name, for a client that treats the
//!   listener as one provider serving many models.
use crate::relay::{OutBody, json_response};
use crate::{
    config::ForwarderConfig,
    forwarder::Forwarder,
    pool::{IdlePool, OriginPools, Upstream},
    telemetry::Telemetry,
};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body::Body;
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::sync::Arc;

pub const STATS_PATH: &str = "/__portway/stats";
pub const HEALTH_PATH: &str = "/__portway/health";
pub const CAPABILITIES_PATH: &str = "/__portway/capabilities";

/// The first segment of every management path, on every hop.
const RESERVED_SEGMENT: &str = "__portway";
/// The route name of the one upstream in single-upstream mode.
pub const SINGLE_ROUTE: &str = "upstream";

pub struct Router {
    /// Every forwarder, mounts first: what stats, negotiation and reload see.
    routes: Vec<(String, Arc<Forwarder>)>,
    /// `/<name>/...` goes to this forwarder as `/...`.
    mounts: Vec<(String, Arc<Forwarder>)>,
    /// Chosen by the JSON `model` of a request outside every mount.
    models: Vec<(String, Arc<Forwarder>)>,
    /// Single-upstream mode: the one place everything goes, path untouched.
    root: Option<Arc<Forwarder>>,
    /// Distinct upstream pools, one per `(scheme, host, port)` origin.
    pools: Vec<Arc<IdlePool>>,
    config: ForwarderConfig,
}
impl Router {
    /// `mounts` answer under `/<name>/`; `models` are chosen by the JSON
    /// `model` field at the root. Either list may be empty, not both.
    pub fn build(
        config: &ForwarderConfig,
        mounts: &[(String, String)],
        models: &[(String, String)],
        tls: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Arc<Self>, String> {
        config.validate()?;
        config
            .timeouts
            .validate_routes(mounts.iter().chain(models).map(|(name, _)| name.as_str()))?;
        if mounts.is_empty() && models.is_empty() {
            return Err("at least one upstream is required".into());
        }
        let mut routes: Vec<(String, Arc<Forwarder>)> =
            Vec::with_capacity(mounts.len() + models.len());
        let mut pools = OriginPools::default();
        let mut shared_tls = tls;
        let mut route = |name: &str, url: &str| -> Result<Arc<Forwarder>, String> {
            if name.trim().is_empty() || routes.iter().any(|(taken, _)| taken == name) {
                return Err("route names must be nonempty and unique".into());
            }
            let upstream = Arc::new(Upstream::with_shared_pool(
                url,
                &mut shared_tls,
                Arc::clone(&config.telemetry),
                &mut pools,
            )?);
            let forwarder = Arc::new(Forwarder::new(name, upstream, config));
            routes.push((name.to_owned(), Arc::clone(&forwarder)));
            Ok(forwarder)
        };
        let mut mounted = Vec::with_capacity(mounts.len());
        for (name, url) in mounts {
            mount_name(name, !models.is_empty())?;
            mounted.push((name.clone(), route(name, url)?));
        }
        let mut by_model = Vec::with_capacity(models.len());
        for (name, url) in models {
            by_model.push((name.clone(), route(name, url)?));
        }
        Ok(Arc::new(Self {
            routes,
            mounts: mounted,
            models: by_model,
            root: None,
            pools: pools.into_pools(),
            config: config.clone(),
        }))
    }
    pub fn single(
        config: &ForwarderConfig,
        url: &str,
        tls: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Arc<Self>, String> {
        config.validate()?;
        config.timeouts.validate_routes([SINGLE_ROUTE])?;
        let upstream = Arc::new(Upstream::with_telemetry(
            url,
            tls,
            Arc::clone(&config.telemetry),
        )?);
        let pools = vec![Arc::clone(upstream.pool())];
        let forwarder = Arc::new(Forwarder::new(SINGLE_ROUTE, upstream, config));
        Ok(Arc::new(Self {
            routes: vec![(SINGLE_ROUTE.to_owned(), Arc::clone(&forwarder))],
            mounts: Vec::new(),
            models: Vec::new(),
            root: Some(forwarder),
            pools,
            config: config.clone(),
        }))
    }
    /// The effective forwarding settings shared by this router's routes.
    pub fn config(&self) -> &ForwarderConfig {
        &self.config
    }
    pub fn telemetry(&self) -> &Arc<Telemetry> {
        &self.config.telemetry
    }
    /// Distinct warm connections parked across this router's upstream pools.
    ///
    /// Routes that target the same `(scheme, host, port)` origin share a pool,
    /// so summing each route's `idle_conns` would count shared sockets more
    /// than once.
    pub fn idle_conns(&self) -> usize {
        self.pools.iter().map(|pool| pool.idle_count()).sum()
    }
    pub async fn negotiate_all(&self) {
        let mut probes = tokio::task::JoinSet::new();
        for (_, fwd) in &self.routes {
            let fwd = Arc::clone(fwd);
            probes.spawn(async move { fwd.negotiate().await });
        }
        while probes.join_next().await.is_some() {}
    }
    /// Preserve compatible origin learning without sharing pools or changing active requests.
    pub fn inherit_origin_state(&self, previous: &Self) {
        for (name, next) in &self.routes {
            if let Some(old) = previous.route(name) {
                next.inherit_origin_state(old);
            }
        }
    }
    /// Every upstream, by route name: the mounts, then the models, or the one
    /// upstream (named `upstream`) in single-upstream mode.
    pub fn routes(&self) -> &[(String, Arc<Forwarder>)] {
        &self.routes
    }
    fn route(&self, name: &str) -> Option<&Arc<Forwarder>> {
        self.routes
            .iter()
            .find(|(taken, _)| taken == name)
            .map(|(_, f)| f)
    }
    fn model_names(&self) -> Vec<&str> {
        self.models.iter().map(|(name, _)| name.as_str()).collect()
    }
    /// The mount the first path segment names, with the path and the
    /// path-and-query as they go upstream: that segment removed, the query
    /// kept. `/codex/models?x=1` reaches the `codex` mount as `/models?x=1`
    /// and `/codex` as `/`.
    fn mount(&self, path: &str, path_and_query: &str) -> Option<(&Arc<Forwarder>, String, String)> {
        let segment = path.strip_prefix('/')?.split('/').next()?;
        let forwarder = self
            .mounts
            .iter()
            .find(|(name, _)| name == segment)
            .map(|(_, f)| f)?;
        let cut = 1 + segment.len();
        let rest = match &path[cut..] {
            "" => "/".to_owned(),
            rest => rest.to_owned(),
        };
        let rest_and_query = match path_and_query.get(cut..).unwrap_or("") {
            "" => "/".to_owned(),
            tail if tail.starts_with('?') => format!("/{tail}"),
            tail => tail.to_owned(),
        };
        Some((forwarder, rest, rest_and_query))
    }

    pub async fn handle<B>(self: Arc<Self>, request: Request<B>) -> Response<OutBody>
    where
        B: Body<Data = Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let (parts, incoming) = request.into_parts();
        let path = parts.uri.path().to_owned();
        let path_and_query = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/")
            .to_owned();
        if parts.method == Method::GET && path == HEALTH_PATH {
            return json_response(
                StatusCode::OK,
                serde_json::json!({"status":"ok","mode":if self.root.is_some() {"forward"} else {"router"}}),
            );
        }
        if parts.method == Method::GET && path == STATS_PATH {
            let upstreams: serde_json::Map<String, serde_json::Value> = self
                .routes
                .iter()
                .map(|(n, f)| (n.clone(), f.snapshot()))
                .collect();
            return json_response(StatusCode::OK, serde_json::json!({"upstreams":upstreams}));
        }
        if parts.method == Method::CONNECT || parts.headers.contains_key(http::header::UPGRADE) {
            return invalid_request(
                StatusCode::NOT_IMPLEMENTED,
                "Tunnels and protocol upgrades are not supported.",
                None,
            );
        }
        if has_dot_segment(&path) {
            return invalid_request(
                StatusCode::BAD_REQUEST,
                "Request path must not contain dot segments.",
                None,
            );
        }
        let scope = parts
            .extensions
            .get::<crate::dict::DictionaryScope>()
            .cloned()
            .unwrap_or_else(|| crate::dict::DictionaryScope::from_headers(&parts.headers));
        // A mount is chosen by the path alone, so the body goes upstream as
        // it came, encoded or not; it is read only to record which model the
        // request named.
        if let Some((forwarder, rest, rest_and_query)) = self.mount(&path, &path_and_query) {
            let body = match crate::body::collect_raw(incoming, self.config.max_body_bytes).await {
                Ok(body) => body,
                Err(err) => return invalid_request(err.status(), &err.to_string(), None),
            };
            let named = named_for_path(&parts.headers, &rest, &body);
            return forwarder
                .handle_scoped(
                    parts.method,
                    rest_and_query,
                    rest,
                    parts.headers,
                    body,
                    scope,
                    named,
                )
                .await;
        }
        if let Some(root) = &self.root {
            let body = match crate::body::collect_raw(incoming, self.config.max_body_bytes).await {
                Ok(body) => body,
                Err(err) => return invalid_request(err.status(), &err.to_string(), None),
            };
            let named = named_for_path(&parts.headers, &path, &body);
            return root
                .handle_scoped(
                    parts.method,
                    path_and_query,
                    path,
                    parts.headers,
                    body,
                    scope,
                    named,
                )
                .await;
        }
        if self.models.is_empty() {
            // Only mounts are configured: nothing answers at the root, and
            // the message names where the upstreams are instead.
            let mut mounted: Vec<String> =
                self.mounts.iter().map(|(n, _)| format!("/{n}")).collect();
            mounted.sort();
            return invalid_request(
                StatusCode::NOT_FOUND,
                &format!(
                    "No upstream is mounted at {path:?}. Mounted: {}",
                    mounted.join(", ")
                ),
                None,
            );
        }
        if parts.method == Method::GET && path == "/v1/models" {
            let data: Vec<_> = self.model_names().into_iter().map(|id| serde_json::json!({"id":id,"object":"model","created":0,"owned_by":"configured"})).collect();
            return json_response(
                StatusCode::OK,
                serde_json::json!({"object":"list","data":data}),
            );
        }
        let encoded = parts
            .headers
            .get_all(http::header::CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
        if encoded {
            return invalid_request(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Model routing requires an uncompressed JSON body.",
                None,
            );
        }
        let body = match crate::body::collect_raw(incoming, self.config.max_body_bytes).await {
            Ok(body) => body,
            Err(err) => return invalid_request(err.status(), &err.to_string(), None),
        };
        let mut model = query_model(parts.uri.query());
        let mut tier = None;
        if !body.is_empty() {
            let Ok(fields) = serde_json::from_slice::<NamedFields>(&body) else {
                return invalid_request(StatusCode::BAD_REQUEST, "Expected a JSON object.", None);
            };
            // A query parameter never rescues a non-empty body that omits `model`.
            model = fields.model;
            tier = pricing_class(fields.speed, fields.service_tier);
        }
        let Some(forwarder) = model
            .as_deref()
            .and_then(|m| self.models.iter().find(|(name, _)| name == m))
            .map(|(_, f)| f)
        else {
            // Naming the requested model — or its absence — makes the 400
            // actionable without re-reading the request.
            let message = match model.as_deref() {
                Some(requested) => format!(
                    "Unknown model {requested:?}. Specify a supported model: {}",
                    self.model_names().join(", ")
                ),
                None => format!(
                    "Specify a supported model: {}",
                    self.model_names().join(", ")
                ),
            };
            return invalid_request(StatusCode::BAD_REQUEST, &message, Some("model"));
        };
        forwarder
            .handle_scoped(
                parts.method,
                path_and_query,
                path,
                parts.headers,
                body,
                scope,
                Named { model, tier },
            )
            .await
    }
}

/// Only the recorded fields are kept; every other value is skipped as it is
/// read.
#[derive(Default)]
struct NamedFields {
    model: Option<String>,
    service_tier: Option<String>,
    speed: Option<String>,
}

impl<'de> Deserialize<'de> for NamedFields {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum Field {
            Model,
            ServiceTier,
            Speed,
            #[serde(other)]
            Ignore,
        }
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = NamedFields;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = NamedFields::default();
                while let Some(key) = map.next_key::<Field>()? {
                    // Preserve the old JSON object's last-value-wins behavior,
                    // including a non-string replacing an earlier string.
                    match key {
                        Field::Model => fields.model = map.next_value::<StringField>()?.0,
                        Field::ServiceTier => {
                            fields.service_tier = map.next_value::<StringField>()?.0
                        }
                        Field::Speed => fields.speed = map.next_value::<StringField>()?.0,
                        Field::Ignore => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(fields)
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

/// Keep strings but skip every other JSON value without building its tree.
struct StringField(Option<String>);
impl<'de> Deserialize<'de> for StringField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StringOrIgnored;
        impl<'de> Visitor<'de> for StringOrIgnored {
            type Value = StringField;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(StringField(Some(value.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(StringField(Some(value)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(StringField(None))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                self.visit_unit()
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                self.visit_unit()
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                self.visit_unit()
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                self.visit_unit()
            }
            fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<Self::Value, S::Error> {
                IgnoredAny.visit_seq(seq)?;
                self.visit_unit()
            }
            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                IgnoredAny.visit_map(map)?;
                self.visit_unit()
            }
        }
        deserializer.deserialize_any(StringOrIgnored)
    }
}

/// What a request names in its JSON body and is recorded under. Neither
/// field has any part in where it goes; routing has its own rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Named {
    /// The string `model`. Prices are keyed by it.
    pub model: Option<String>,
    /// The class a vendor bills the request in at rates of its own: the
    /// string `speed` when there is one (Anthropic's fast mode), else the
    /// string `service_tier` (OpenAI's Fast and Ultrafast). A vendor's
    /// standard class is usually the absence of both.
    pub tier: Option<String>,
}

/// `speed` decides where a body names both: Anthropic prices by it, while its
/// `service_tier` asks for capacity rather than for a price.
fn pricing_class(speed: Option<String>, service_tier: Option<String>) -> Option<String> {
    speed.or(service_tier)
}

/// What a request names: the string `model`, and the tier from `speed` and
/// `service_tier`, of its JSON object body, read in one pass. Empty for a body
/// that is encoded or is not a JSON object, and each field `None` where the
/// body names no string.
pub fn named(headers: &HeaderMap, body: &[u8]) -> Named {
    let encoded = headers
        .get_all(http::header::CONTENT_ENCODING)
        .iter()
        .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
    if encoded || body.is_empty() {
        return Named::default();
    }
    let Ok(fields) = serde_json::from_slice::<NamedFields>(body) else {
        return Named::default();
    };
    Named {
        model: fields.model,
        tier: pricing_class(fields.speed, fields.service_tier),
    }
}

/// A generation RPC on Cloud Code, a model, or a deployed Vertex endpoint.
/// Endpoint IDs identify deployments and are not model names for pricing.
pub fn generate_action<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    if *method != Method::POST {
        return None;
    }
    let mut segments = path.split('?').next()?.rsplit('/');
    let (target, action) = segments.next()?.rsplit_once(':')?;
    if target.is_empty() || !matches!(action, "generateContent" | "streamGenerateContent") {
        return None;
    }
    (target == "v1internal" || matches!(segments.next(), Some("models" | "endpoints")))
        .then_some(action)
}

/// Model name carried in a Gemini/Vertex custom-method path such as
/// `/v1beta/models/gemini-2.5-pro:streamGenerateContent` or
/// `/v1/projects/p/locations/l/publishers/google/models/gemini-2.5-pro:generateContent`.
pub fn path_model(path: &str) -> Option<String> {
    let path = path.split('?').next().unwrap_or(path);
    let mut segments = path.rsplit('/');
    let last = segments.next()?;
    let parent = segments.next()?;
    if parent != "models" {
        return None;
    }
    let (model, action) = last.rsplit_once(':')?;
    if model.is_empty()
        || action.is_empty()
        || !action
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some(model.to_owned())
}

/// Like [`named`], falling back to [`path_model`] when the request body does
/// not name a model (for example, Gemini REST requests or pre-encoded bodies).
pub fn named_for_path(headers: &HeaderMap, path: &str, body: &[u8]) -> Named {
    let mut found = named(headers, body);
    if found.model.is_none() {
        found.model = path_model(path);
    }
    found
}

/// A mount is one path segment, so a client's base URL can end in it and
/// the proxy's own paths cannot collide with it.
fn mount_name(name: &str, with_models: bool) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~');
    if name.is_empty() || name == "." || name == ".." || !name.chars().all(plain) {
        return Err(format!(
            "upstream name {name:?} is not a path segment: use letters, digits, '-', '.', '_' or '~'"
        ));
    }
    if name == RESERVED_SEGMENT {
        return Err(format!(
            "upstream name {name:?} is reserved for management paths"
        ));
    }
    if with_models && name == "v1" {
        return Err(
            "an upstream named \"v1\" would hide the /v1 paths that [models] routes".into(),
        );
    }
    Ok(())
}

fn query_model(query: Option<&str>) -> Option<String> {
    let query = query?;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "model").then(|| percent_decode(value))
    })
}

/// Rejects raw and percent-encoded dot segments (`.` / `..`) so a request
/// cannot traverse out of a mount or upstream `base_path`, while still
/// allowing legitimate encoded slashes inside a single identifier (e.g.
/// `/v1/models/org%2Fmodel`).
pub(crate) fn has_dot_segment(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    for segment in path.split('/') {
        if segment == "." || segment == ".." {
            return true;
        }
        if segment.contains('\\') && segment.split('\\').any(|part| part == "." || part == "..") {
            return true;
        }
        if segment.contains('%') {
            let decoded = percent_decode_path(segment);
            if decoded
                .split(['/', '\\'])
                .any(|part| part == "." || part == "..")
            {
                return true;
            }
        }
    }
    false
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("ascii hex");
            out.push(u8::from_str_radix(hex, 16).expect("valid hex byte"));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("ascii hex");
                out.push(u8::from_str_radix(hex, 16).expect("valid hex byte"));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn invalid_request(status: StatusCode, message: &str, param: Option<&str>) -> Response<OutBody> {
    json_response(
        status,
        serde_json::json!({
            "error": {
                "message": message,
                "type": "invalid_request_error",
                "param": param,
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_second_content_encoding_cannot_hide_behind_identity() {
        let router = router(&[], &["model-a"]).unwrap();
        let request = Request::post("/v1/messages")
            .header("content-encoding", "identity")
            .header("content-encoding", "gzip")
            .body(http_body_util::Full::new(Bytes::from_static(
                br#"{"model":"model-a"}"#,
            )))
            .unwrap();
        assert_eq!(
            named(request.headers(), br#"{"model":"model-a"}"#),
            Named::default()
        );
        assert_eq!(
            router.handle(request).await.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }

    #[test]
    fn routing_fields_match_json_object_semantics_without_retaining_other_values() {
        for text in [
            r#"{"model":"first","model":"last","speed":"fast","speed":null,"service_tier":"priority"}"#,
            r#"{"model":"first","model":{"nested":[null,false,4,{"a":"b"}]},"speed":true}"#,
            r#"{"model":"m\u0031","service_tier":["ignored"],"speed":1.2,"messages":[{"content":"skipped"}]}"#,
            r#"{"model":-1,"speed":false,"service_tier":null}"#,
            r#"{}"#,
        ] {
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            let string = |key| value.get(key).and_then(|v| v.as_str()).map(str::to_owned);
            assert_eq!(
                named(&HeaderMap::new(), text.as_bytes()),
                Named {
                    model: string("model"),
                    tier: string("speed").or_else(|| string("service_tier")),
                },
                "{text}"
            );
        }
        for invalid in [
            "[]",
            "null",
            r#"{"model":"ok","messages":[1,]}"#,
            r#"{"model":"ok"} trailing"#,
        ] {
            assert!(
                serde_json::from_str::<NamedFields>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    fn router(mounts: &[&str], models: &[&str]) -> Result<Arc<Router>, String> {
        let pair = |name: &&str| ((*name).to_owned(), "http://example.test".to_owned());
        Router::build(
            &ForwarderConfig::default(),
            &mounts.iter().map(pair).collect::<Vec<_>>(),
            &models.iter().map(pair).collect::<Vec<_>>(),
            None,
        )
    }

    #[test]
    fn a_mount_takes_its_segment_and_leaves_the_query() {
        let router = router(&["codex", "anthropic"], &[]).unwrap();
        let cases = [
            (
                "/codex/models",
                "/codex/models?client_version=1",
                "/models",
                "/models?client_version=1",
            ),
            ("/codex", "/codex", "/", "/"),
            ("/codex", "/codex?x=1", "/", "/?x=1"),
            ("/codex/", "/codex/", "/", "/"),
            (
                "/anthropic/v1/messages",
                "/anthropic/v1/messages",
                "/v1/messages",
                "/v1/messages",
            ),
        ];
        for (path, path_and_query, rest, rest_and_query) in cases {
            let (forwarder, got, got_and_query) = router.mount(path, path_and_query).unwrap();
            assert_eq!(forwarder.name, path[1..].split('/').next().unwrap());
            assert_eq!(
                (got.as_str(), got_and_query.as_str()),
                (rest, rest_and_query),
                "{path}"
            );
        }
        for path in [
            "/",
            "/v1/messages",
            "/codexx/models",
            "/Codex/models",
            "/__portway/stats",
        ] {
            assert!(router.mount(path, path).is_none(), "{path}");
        }
    }

    #[test]
    fn mount_names_are_single_segments_outside_the_reserved_ones() {
        for name in ["anthropic", "my-api", "v2", "a.b_c~"] {
            assert!(router(&[name], &[]).is_ok(), "{name}");
        }
        for name in ["", "a/b", "a b", "a?b", ".", "..", "__portway", "a%20b"] {
            assert!(router(&[name], &[]).is_err(), "{name:?}");
        }
        assert!(router(&["v1"], &[]).is_ok());
        assert!(router(&["v1"], &["model-a"]).is_err());
        assert!(router(&["same"], &["same"]).is_err());
        assert!(router(&[], &[]).is_err());
    }

    #[test]
    fn the_named_fields_are_the_strings_of_a_plain_json_object() {
        let plain = HeaderMap::new();
        let mut encoded = HeaderMap::new();
        encoded.insert("content-encoding", "zstd".parse().unwrap());
        let mut identity = HeaderMap::new();
        identity.insert("content-encoding", "identity".parse().unwrap());
        let body = br#"{"messages":[{"role":"user","content":"hi"}],"model":"m-1","service_tier":"tier-a","stream":true}"#;
        let both = Named {
            model: Some("m-1".into()),
            tier: Some("tier-a".into()),
        };
        assert_eq!(named(&plain, body), both);
        assert_eq!(named(&identity, body), both);
        assert_eq!(named(&encoded, body), Named::default());
        for body in [
            &b""[..],
            b"{}",
            b"[]",
            b"null",
            b"{",
            br#"{"model":5,"service_tier":5,"speed":5}"#,
            br#"{"model":null,"service_tier":null,"speed":null}"#,
        ] {
            assert_eq!(named(&plain, body), Named::default(), "{body:?}");
        }
        // Each is read on its own: a standard-class request names no tier.
        assert_eq!(
            named(&plain, br#"{"model":"m-1"}"#),
            Named {
                model: Some("m-1".into()),
                tier: None,
            }
        );
        // A `speed` is the tier, and outranks a `service_tier` beside it.
        let speed = |body: &[u8]| named(&plain, body).tier;
        assert_eq!(
            speed(br#"{"model":"m-1","speed":"tier-b"}"#).as_deref(),
            Some("tier-b")
        );
        assert_eq!(
            speed(br#"{"model":"m-1","service_tier":"tier-a","speed":"tier-b"}"#).as_deref(),
            Some("tier-b")
        );
        assert_eq!(
            speed(br#"{"model":"m-1","service_tier":"tier-a","speed":7}"#).as_deref(),
            Some("tier-a"),
            "a speed that is not a string names nothing"
        );
    }

    #[test]
    fn routes_list_mounts_first_and_single_mode_names_its_one_upstream() {
        let router = router(&["codex"], &["model-a"]).unwrap();
        let names: Vec<&str> = router.routes().iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["codex", "model-a"]);
        let single =
            Router::single(&ForwarderConfig::default(), "http://example.test", None).unwrap();
        assert_eq!(single.routes()[0].0, SINGLE_ROUTE);
        assert!(single.root.is_some());
    }

    #[test]
    fn dot_segment_and_percent_decoding_checks_reject_traversal_and_malformed_hex() {
        for bad in [
            "/..",
            "/.",
            "/codex/../admin",
            "/codex/./admin",
            "/codex/%2e%2e/admin",
            "/codex/.%2e/admin",
            "/codex/%2e./admin",
            "/codex/..%2fadmin",
            "/codex/..%5cadmin",
            "/codex/a\\..\\b",
        ] {
            assert!(has_dot_segment(bad), "expected rejection for {bad}");
        }
        for good in [
            "/",
            "/v1/models/meta-llama%2FLlama-3",
            "/v1.0/chat/completions",
            "/v1/files/a..b.json",
            "/upload?q=%2F..%2F&x=a+b",
            "*",
        ] {
            assert!(!has_dot_segment(good), "unexpected rejection for {good}");
        }
        assert_eq!(percent_decode("a%+fb"), "a% fb");
        assert_eq!(percent_decode("a%2Fb+c"), "a/b c");
        assert_eq!(
            query_model(Some("model=gpt%2F4+mini")).as_deref(),
            Some("gpt/4 mini")
        );
    }

    #[test]
    fn gemini_and_vertex_paths_extract_the_model_without_matching_catalogs() {
        for (path, expected) in [
            (
                "/v1beta/models/gemini-2.5-pro:streamGenerateContent",
                Some("gemini-2.5-pro"),
            ),
            (
                "/v1/models/gemini-2.5-flash:generateContent?alt=sse",
                Some("gemini-2.5-flash"),
            ),
            (
                "/v1alpha/models/gemini-3-pro-preview:countTokens",
                Some("gemini-3-pro-preview"),
            ),
            (
                "/v1/projects/p/locations/us-central1/publishers/google/models/gemini-2.5-pro:streamGenerateContent",
                Some("gemini-2.5-pro"),
            ),
            (
                "/models/gemini-2.5-pro:generateContent",
                Some("gemini-2.5-pro"),
            ),
            ("/v1/models", None),
            ("/v1beta/models", None),
            ("/v1beta/models/", None),
            ("/v1beta/models/gemini-2.5-pro", None),
            ("/v1beta/models/:generateContent", None),
            ("/v1beta/models/gemini-2.5-pro:", None),
            ("/v1beta/models/gemini-2.5-pro:bad-action", None),
            (
                "/v1/projects/p/locations/l/endpoints/123:streamGenerateContent",
                None,
            ),
            ("/v1/chat/completions", None),
            ("/v1/messages", None),
        ] {
            assert_eq!(path_model(path).as_deref(), expected, "{path}");
        }

        let plain = HeaderMap::new();
        let mut encoded = HeaderMap::new();
        encoded.insert("content-encoding", "zstd".parse().unwrap());
        let path = "/v1beta/models/gemini-2.5-pro:streamGenerateContent";
        assert_eq!(
            named_for_path(&plain, path, br#"{"contents":[]}"#)
                .model
                .as_deref(),
            Some("gemini-2.5-pro")
        );
        assert_eq!(
            named_for_path(&encoded, path, b"compressed")
                .model
                .as_deref(),
            Some("gemini-2.5-pro")
        );
        assert_eq!(
            named_for_path(&plain, path, br#"{"model":"body-wins"}"#)
                .model
                .as_deref(),
            Some("body-wins")
        );
    }
}
