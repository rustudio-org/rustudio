//! HttpService's real requests. Each request runs on its own thread (ureq);
//! the calling script yields on the task scheduler until the answer is in
//! (services.luau polls `poll` once a frame), as Studio's *Async calls yield.
//! Studio's rules, checked in a Run test (Studio 0.744, an offline Studio):
//! - HttpEnabled off: "HTTP requests are not enabled. Enable via Experience
//!   Settings", with "Go to Experience Settings and turn on Allow HTTP
//!   requests." printed once first (blue).
//! - Roblox's own domains: "HttpService is not allowed to access that Roblox
//!   resource"; not http(s): "URL must be http"; a GET / HEAD with a Body:
//!   "Invalid request options, Body should be empty for 'GET' or 'HEAD'
//!   method"; RequestAsync without Url: "Invalid request options".
//! - A game script's request to this computer or its network: "Request to
//!   private/reserved IP addresses is not allowed" (Studio 0.751).
//! - Get/PostAsync on a non-2xx answer: "HTTP 404 (Not Found)" over
//!   HTTP/1.1, "HTTP 404" over HTTP/2; transport failures "HttpError:
//!   ConnectFail" / "DnsResolve"; lower-case or unknown methods "HttpError:
//!   Aborted". Restricted headers, header and URL types, Body checks and
//!   the scheme are checked before HttpEnabled. (Measured in the real,
//!   signed-in Studio 0.746 against httpbin.org.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

pub struct Response {
    pub status: u16,
    pub status_message: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Whose request it is, which decides what it may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// A game script: public addresses only.
    Game,
    /// A plugin: this computer too (Rojo and other tools serve there).
    Plugin,
    /// CoreScripts, built-in plugins, the command bar.
    Studio,
}

impl Caller {
    pub fn of(lua: &mlua::Lua) -> Caller {
        use crate::runtime::security;
        match security::current(lua) {
            security::GAME => Caller::Game,
            security::PLUGIN_IDENT => Caller::Plugin,
            _ => Caller::Studio,
        }
    }
}

/// What a game script's request to a private or reserved address fails with
/// (Studio 0.751's text).
pub const PRIVATE_ADDRESS: &str = "Request to private/reserved IP addresses is not allowed";

type Done = HashMap<u64, Result<Response, String>>;

fn done() -> &'static Mutex<Done> {
    static D: OnceLock<Mutex<Done>> = OnceLock::new();
    D.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Roblox's own web services are off limits to HttpService.
pub fn is_roblox_domain(url: &str) -> bool {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    // (rbxcdn.com is reachable: Studio fetched tr.rbxcdn.com, 404.)
    host == "roblox.com" || host.ends_with(".roblox.com")
}

/// Headers scripts may not set (Studio 0.746: 'Header "Host" is not
/// allowed!'); Cookie, Origin, Authorization… are allowed.
pub fn restricted_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("roblox-")
        || matches!(n.as_str(), "user-agent" | "content-length" | "host" | "connection" | "accept-encoding" | "x-forwarded-for")
}

/// The script's headers plus what Studio adds to every request (seen at
/// httpbin.org/headers): Accept */*, Cache-Control no-cache, Roblox-Id (the
/// place id), a W3C Traceparent and Studio's User-Agent. (Studio also asks
/// for deflate / zstd; here only gzip, which the client decodes.)
///
/// A body whose type the script doesn't give is sent as application/json.
/// ESTIMATE: Roblox's docs only say that RequestAsync doesn't detect the
/// body's format. That Studio names some type follows from public plugins
/// that give none and work with servers that read no body without one; which
/// type is not documented. This is PostAsync's documented default.
pub fn studio_headers(mut h: Vec<(String, String)>, place_id: i64, body: bool) -> Vec<(String, String)> {
    let has = |h: &[(String, String)], k: &str| h.iter().any(|(n, _)| n.eq_ignore_ascii_case(k));
    if body && !has(&h, "Content-Type") {
        h.push(("Content-Type".into(), "application/json".into()));
    }
    if !has(&h, "Accept") {
        h.push(("Accept".into(), "*/*".into()));
    }
    if !has(&h, "Cache-Control") {
        h.push(("Cache-Control".into(), "no-cache".into()));
    }
    h.push(("Roblox-Id".into(), place_id.to_string()));
    let r = |n: usize| -> String {
        let mut x = rustudio_core::time::SystemTime::now().duration_since(rustudio_core::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) as u64
            ^ NEXT.load(Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (0..n)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                format!("{:x}", (x >> (i % 8)) & 0xf)
            })
            .collect()
    };
    h.push(("Traceparent".into(), format!("00-{}-{}-00", r(32), r(16))));
    h
}

pub fn start(req: Request, caller: Caller) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    #[cfg(target_arch = "wasm32")]
    {
        wasm_bindgen_futures::spawn_local(async move {
            let r = run_wasm(req, caller, false).await;
            done().lock().unwrap().insert(id, r);
        });
        return id;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    std::thread::Builder::new()
        .name("rustudio-http".into())
        .spawn(move || {
            let r = {
                let _p = rustudio_core::profiler::scope("http_request", rustudio_core::profiler::Cat::Network);
                run(req, caller)
            };
            done().lock().unwrap().insert(id, r);
        })
        .ok();
    id
    }
}

/// Synthetic 200 OK JSON answers for internal Studio/CoreScript requests
/// targeting local multi-client test players (`UserId <= 0`: `Player1 = -1`,
/// `Player2 = -2`, …). Live Roblox web APIs reject negative UserIds with HTTP
/// 400 (causing unhandled Promise rejections in CoreScripts like
/// `SocialContextToastDispatcher`) or return empty profiles that CoreScripts
/// retry in a tight loop until HTTP 429 rate-limited.
fn local_test_user_response(req: &Request) -> Option<Response> {
    let json_ok = |body: String| Response {
        status: 200,
        status_message: "OK".to_string(),
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        body: body.into_bytes(),
    };
    let rest = req.url.split_once("://").map(|(_, r)| r)?;
    let (host_port, path_and_query) = rest.split_once('/')?;
    let host = host_port.split(':').next()?.to_ascii_lowercase();
    let (path, query) = path_and_query.split_once('?').unwrap_or((path_and_query, ""));

    // GET https://friends.roblox.com/v1/users/{uid}/friends/statuses?userIds=...
    if host == "friends.roblox.com"
        && req.method.eq_ignore_ascii_case("GET")
        && path.starts_with("v1/users/")
        && path.ends_with("/friends/statuses")
    {
        let uid_str = path
            .strip_prefix("v1/users/")?
            .strip_suffix("/friends/statuses")?;
        let uid: i64 = uid_str.parse().ok()?;
        let mut target_ids: Vec<i64> = Vec::new();
        for pair in query.split('&') {
            if let Some(vals) = pair.strip_prefix("userIds=") {
                for s in vals.split([',']) {
                    if let Ok(id) = s.trim().parse::<i64>() {
                        target_ids.push(id);
                    }
                }
            }
        }
        if uid <= 0 || (!target_ids.is_empty() && target_ids.iter().all(|&id| id <= 0)) {
            let data: Vec<serde_json::Value> = target_ids
                .into_iter()
                .map(|id| serde_json::json!({ "id": id, "status": "NotFriends" }))
                .collect();
            return Some(json_ok(serde_json::json!({ "data": data }).to_string()));
        }
    }

    // GET https://groups.roblox.com/v2/users/{uid}/groups/roles
    if host == "groups.roblox.com"
        && req.method.eq_ignore_ascii_case("GET")
        && path.starts_with("v2/users/")
        && path.ends_with("/groups/roles")
    {
        let uid_str = path
            .strip_prefix("v2/users/")?
            .strip_suffix("/groups/roles")?;
        if let Ok(uid) = uid_str.parse::<i64>() {
            if uid <= 0 {
                return Some(json_ok(r#"{"data":[]}"#.to_string()));
            }
        }
    }

    // POST https://apis.roblox.com/user-profile-api/v1/user/profiles/get-profiles
    if host == "apis.roblox.com"
        && req.method.eq_ignore_ascii_case("POST")
        && path == "user-profile-api/v1/user/profiles/get-profiles"
    {
        let body = req.body.as_deref()?;
        let v: serde_json::Value = serde_json::from_slice(body).ok()?;
        let arr = v.get("userIds")?.as_array()?;
        if arr.is_empty() {
            return None;
        }
        let mut ids: Vec<i64> = Vec::with_capacity(arr.len());
        for item in arr {
            let id = item
                .as_i64()
                .or_else(|| item.as_str().and_then(|s| s.parse::<i64>().ok()))?;
            if id > 0 {
                return None;
            }
            ids.push(id);
        }
        let details: Vec<serde_json::Value> = ids
            .into_iter()
            .map(|id| {
                let name = if id < 0 {
                    format!("Player{}", id.unsigned_abs())
                } else {
                    "Player".to_string()
                };
                serde_json::json!({
                    "userId": id,
                    "names": {
                        "combinedName": name,
                        "username": name,
                        "displayName": name,
                        "alias": "",
                        "contactName": serde_json::Value::Null,
                        "platformName": serde_json::Value::Null,
                    }
                })
            })
            .collect();
        return Some(json_ok(
            serde_json::json!({ "profileDetails": details, "errors": [] }).to_string(),
        ));
    }

    None
}

/// A request rustudio answered itself, with JSON.
pub fn answered(status: u16, body: String) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let headers = vec![("content-type".to_string(), "application/json".to_string())];
    let resp = Response { status, status_message: String::new(), headers, body: body.into_bytes() };
    done().lock().unwrap().insert(id, Ok(resp));
    id
}

/// Starts an internal Studio/CoreScript HTTP request (`HttpService:RequestInternal`,
/// `HttpRbxApiService`). Uses the signed-in Roblox session (cookie + CSRF) for
/// `*.roblox.com` URLs when signed in, falling back to unauthenticated HTTP.
pub fn start_internal(req: Request) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Some(resp) = local_test_user_response(&req) {
        done().lock().unwrap().insert(id, Ok(resp));
        return id;
    }
    #[cfg(target_arch = "wasm32")]
    {
        wasm_bindgen_futures::spawn_local(async move {
            let r = run_wasm(req, Caller::Studio, true).await;
            done().lock().unwrap().insert(id, r);
        });
        return id;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    std::thread::Builder::new()
        .name("rustudio-http-internal".into())
        .spawn(move || {
            let r = {
                let _p = rustudio_core::profiler::scope("http_internal", rustudio_core::profiler::Cat::Network);
                run_internal(req)
            };
            done().lock().unwrap().insert(id, r);
        })
        .ok();
    id
    }
}

#[cfg(target_arch = "wasm32")]
async fn run_wasm(req: Request, caller: Caller, internal: bool) -> Result<Response, String> {
    let is_rbx = is_roblox_domain(&req.url);
    if is_rbx {
        let cookie = if internal {
            rustudio_core::assets::session_client()
                .and_then(|c| {
                    c.lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|cl| cl.session.downloader().cookie_value()))
                })
                .or_else(rustudio_account::session::load_active_cookie)
        } else {
            None
        };
        let mut content_type: Option<String> = None;
        let mut extra_owned: Vec<(String, String)> = Vec::new();
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("content-type") {
                content_type = Some(v.clone());
            } else {
                extra_owned.push((k.clone(), v.clone()));
            }
        }
        let extra: Vec<(&str, &str)> = extra_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut resp = rustudio_account::web::web_http::rbx_fetch_with_headers(
            &req.method,
            &req.url,
            cookie.as_deref(),
            None,
            content_type.as_deref(),
            req.body.as_deref(),
            &extra,
        )
        .await
        .map_err(|e| format!("HttpError: ConnectFail ({e})"))?;
        if internal && resp.status == 403 {
            if let Some(tok) = resp.csrf.as_deref() {
                resp = rustudio_account::web::web_http::rbx_fetch_with_headers(
                    &req.method,
                    &req.url,
                    cookie.as_deref(),
                    Some(tok),
                    content_type.as_deref(),
                    req.body.as_deref(),
                    &extra,
                )
                .await
                .map_err(|e| format!("HttpError: ConnectFail ({e})"))?;
            }
        }
        let status = resp.status;
        return Ok(Response {
            status,
            status_message: status_phrase(status).to_string(),
            headers: resp.headers.into_iter().collect(),
            body: resp.bytes,
        });
    }
    // External (non-Roblox) URL: direct browser fetch (requires CORS on target).
    let win = web_sys::window().ok_or_else(|| "HttpError: ConnectFail".to_string())?;
    let init = web_sys::RequestInit::new();
    init.set_method(&req.method);
    if !internal {
        // Untrusted scripts and plugins must never send ambient editor
        // credentials, follow redirects to different origins silently, or
        // request the editor origin itself.
        init.set_redirect(web_sys::RequestRedirect::Error);
        init.set_credentials(web_sys::RequestCredentials::Omit);
        let url = web_sys::Url::new(&req.url).map_err(|_| "HttpError: InvalidUrl")?;
        // (the browser doesn't say which address a name leads to)
        if caller == Caller::Game && rustudio_core::public_net::is_private_host(&url.hostname()) {
            return Err(PRIVATE_ADDRESS.into());
        }
        if url.origin() == win.location().origin().map_err(|_| "HttpError: InvalidUrl")? {
            let msg = if caller == Caller::Plugin {
                "HttpError: Plugins cannot request the editor origin"
            } else {
                "HttpError: Scripts cannot request the editor origin"
            };
            return Err(msg.into());
        }
    }
    if let Some(body) = req.body.as_deref() {
        if !matches!(req.method.as_str(), "GET" | "HEAD") {
            let arr = js_sys::Uint8Array::from(body);
            init.set_body(&arr.into());
        }
    }
    if let Ok(hdrs) = web_sys::Headers::new() {
        for (k, v) in &req.headers {
            if !restricted_header(k) {
                let _ = hdrs.append(k, v);
            }
        }
        init.set_headers(&hdrs.into());
    }
    let promise = win.fetch_with_str_and_init(&req.url, &init);
    let val = wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(|_| "HttpError: ConnectFail".to_string())?;
    let resp: web_sys::Response = wasm_bindgen::JsCast::dyn_into(val)
        .map_err(|_| "HttpError: ConnectFail".to_string())?;
    let status = resp.status();
    let ab = wasm_bindgen_futures::JsFuture::from(
        resp.array_buffer()
            .map_err(|_| "HttpError: ConnectFail".to_string())?,
    )
    .await
    .map_err(|_| "HttpError: ConnectFail".to_string())?;
    let arr = js_sys::Uint8Array::new(&ab);
    let mut body = vec![0u8; arr.length() as usize];
    arr.copy_to(&mut body);
    Ok(Response {
        status,
        status_message: status_phrase(status).to_string(),
        headers: Vec::new(),
        body,
    })
}

#[cfg(target_arch = "wasm32")]
fn status_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_internal(req: Request) -> Result<Response, String> {
    let dbg = std::env::var_os("RUSTUDIO_HTTP_DEBUG").is_some();
    let method = req.method.clone();
    let url = req.url.clone();
    let res = if is_roblox_domain(&req.url) {
        let _ = rustudio_core::assets::wait_for_session(Duration::from_secs(10));
        let session = rustudio_core::assets::session_client()
            .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| c.session.downloader())));
        if let Some(s) = session {
            let (status, status_message, headers, body) = s
                .raw_request(&req.method, &req.url, &req.headers, req.body.as_deref())
                .map_err(|e| format!("HttpError: ConnectFail ({e})"))?;
            Ok(Response { status, status_message, headers, body })
        } else {
            run(req, Caller::Studio)
        }
    } else {
        run(req, Caller::Studio)
    };
    if dbg {
        match &res {
            Ok(r) => {
                let preview: String = String::from_utf8_lossy(&r.body).chars().take(180).collect();
                eprintln!("[HTTP-INT] {method} {url} -> {} ({}B) {}", r.status, r.body.len(), preview);
            }
            Err(e) => eprintln!("[HTTP-INT] {method} {url} -> ERR {e}"),
        }
    }
    res
}

pub fn poll(id: u64) -> Option<Result<Response, String>> {
    done().lock().unwrap().remove(&id)
}

/// The web client of a script's requests.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn agent(config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>, caller: Caller) -> ureq::Agent {
    let config = config
        .http_status_as_error(false)
        .user_agent("RobloxStudio/WinInet RobloxApp/0.746.0.7461269 (GlobalDist; RobloxDirectDownload)");
    match caller {
        Caller::Game => public_agent(config, rustudio_core::public_net::is_public),
        Caller::Plugin | Caller::Studio => config.build().into(),
    }
}

/// [`agent`] for a game script. (Tests let one local address through.)
#[cfg(not(target_arch = "wasm32"))]
fn public_agent(config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>, allowed: fn(std::net::IpAddr) -> bool) -> ureq::Agent {
    rustudio_core::public_net::agent(config, allowed, |_, _| PRIVATE_ADDRESS.into())
}

#[cfg(not(target_arch = "wasm32"))]
fn run(req: Request, caller: Caller) -> Result<Response, String> {
    let config = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30)));
    // (a plugin's permission is for one host: it gets the redirect itself)
    let config = if caller == Caller::Plugin { config.max_redirects(0) } else { config };
    send(&agent(config, caller), req)
}

#[cfg(not(target_arch = "wasm32"))]
fn send(agent: &ureq::Agent, req: Request) -> Result<Response, String> {
    // Studio talks HTTP/2 over TLS where the server offers it, and HTTP/2
    // has no reason phrase (StatusMessage "", "HTTP 404"); plain http is
    // HTTP/1.1 ("Not Found"). This client is HTTP/1.1 only, so https
    // answers are given HTTP/2's empty message.
    let req_https = req.url.starts_with("https://");
    let mut b = ureq::http::Request::builder().method(req.method.as_str()).uri(&req.url);
    for (k, v) in &req.headers {
        b = b.header(k.as_str(), v.as_str());
    }
    let resp = match req.body {
        Some(body) => {
            let r = b.body(body).map_err(|e| e.to_string())?;
            agent.run(r)
        }
        None => {
            let r = b.body(()).map_err(|e| e.to_string())?;
            agent.run(r)
        }
    };
    let https = req_https;
    let mut resp = resp.map_err(describe)?;
    let status = resp.status();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();
    let body = resp
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_vec()
        .map_err(describe)?;
    Ok(Response {
        status: status.as_u16(),
        status_message: if https { String::new() } else { status.canonical_reason().unwrap_or("").to_string() },
        headers,
        body,
    })
}

/// Studio's wording for transport failures.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn describe(e: ureq::Error) -> String {
    match e {
        ureq::Error::HostNotFound => "HttpError: DnsResolve".into(),
        ureq::Error::Timeout(_) => "HttpError: Timedout".into(),
        ureq::Error::ConnectionFailed => "HttpError: ConnectFail".into(),
        ureq::Error::Io(e) if e.get_ref().is_some_and(|e| e.to_string() == PRIVATE_ADDRESS) => PRIVATE_ADDRESS.into(),
        ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => "HttpError: ConnectFail".into(),
        // getaddrinfo failures come back as plain io errors.
        ureq::Error::Io(e) if e.to_string().contains("lookup address") || e.to_string().contains("Name or service not known") => {
            "HttpError: DnsResolve".into()
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "HttpError: SslConnectFail".into(),
        ureq::Error::BadUri(_) => "HttpError: InvalidUrl".into(),
        other => format!("HttpError: Unknown ({other})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roblox_domains() {
        assert!(is_roblox_domain("https://users.roblox.com/v1/users/1"));
        assert!(is_roblox_domain("https://www.ROBLOX.com"));
        assert!(!is_roblox_domain("https://tr.rbxcdn.com/"));
        assert!(restricted_header("roblox-place-id") && restricted_header("Host") && !restricted_header("Cookie"));
        assert!(!is_roblox_domain("https://roproxy.com/x"));
        assert!(!is_roblox_domain("https://example.com/roblox.com"));
    }
    #[test]
    fn studio_adds_its_headers() {
        let h = studio_headers(vec![("Accept".into(), "text/html".into())], 7, false);
        let get = |k: &str| h.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("Accept").as_deref(), Some("text/html"));
        assert_eq!(get("Roblox-Id").as_deref(), Some("7"));
        assert_eq!(get("Cache-Control").as_deref(), Some("no-cache"));
        let tp = get("Traceparent").unwrap();
        assert_eq!(tp.len(), 55);
        assert!(tp.starts_with("00-") && tp.ends_with("-00"));
        assert_eq!(get("Content-Type"), None, "no body, no type");
    }

    /// What a server gets from scripts that send a body with and without its
    /// type (as a plugin: those reach this computer).
    #[test]
    fn a_body_always_has_one_content_type() {
        use crate::runtime::*;
        let server = rustudio_account::mock::MockServer::start(std::sync::Arc::new(|_| rustudio_account::mock::MockReply::json(200, "{}"))).unwrap();
        let mut d = rustudio_core::doc::Document::new_place();
        let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let source = format!(
            r#"
            local http, url = game:GetService("HttpService"), "{}/"
            local function put(headers) http:RequestAsync({{ Url = url, Method = "PUT", Body = "hello", Headers = headers }}) end
            put(nil)
            put({{ ["content-type"] = "text/plain" }})
            http:PostAsync(url, "hello")
            http:PostAsync(url, "hello", Enum.HttpContentType.TextXml)
            http:PostAsync(url, "hello", nil, false, {{ ["content-type"] = "text/plain" }})
            http:RequestAsync({{ Url = url, Method = "DELETE" }})
            "#,
            server.base
        );
        let script = d.dom.insert(parent, rbx_dom_weak::InstanceBuilder::new("Script").with_property("Source", source));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Edit));
        rt.bind_globals().unwrap();
        rt.run_script_as(script, security::PLUGIN_IDENT);
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while server.requests().len() < 6 && std::time::Instant::now() < end {
            rt.step(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(2));
        }
        let output = rt.leave().output;
        let types: Vec<Vec<String>> = server
            .requests()
            .iter()
            .map(|r| r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone()).collect())
            .collect();
        let want: [&[&str]; 6] = [&["application/json"], &["text/plain"], &["application/json"], &["text/xml"], &["text/plain"], &[]];
        assert_eq!(types, want, "{output:?}");
    }

    /// What a script gets from a request to `url`, run as `identity`.
    fn ask_as(identity: u8, url: &str) -> String {
        use crate::runtime::*;
        let mut d = rustudio_core::doc::Document::new_place();
        let root = d.dom.root_ref();
        let http = d.find_child(root, "HttpService").unwrap_or_else(|| d.dom.insert(root, rbx_dom_weak::InstanceBuilder::new("HttpService")));
        d.dom.get_by_ref_mut(http).unwrap().properties.insert("HttpEnabled".into(), true.into());
        let parent = d.find_child(root, "ServerScriptService").unwrap();
        let source = format!(
            "local ok, got = pcall(function() return game:GetService('HttpService'):GetAsync('{url}') end)
             workspace:SetAttribute('Got', tostring(ok) .. ' ' .. tostring(got))"
        );
        let script = d.dom.insert(parent, rbx_dom_weak::InstanceBuilder::new("Script").with_property("Source", source));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script_as(script, identity);
        let end = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            rt.step(1.0 / 60.0);
            let got: Option<String> = rt.lua.load("return workspace:GetAttribute('Got')").eval().unwrap();
            match got {
                Some(got) => return got,
                None if std::time::Instant::now() > end => panic!("no answer from {url}"),
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    /// A game script can't reach this computer or its network, whatever way
    /// the address is written; a plugin can (Studio 0.751).
    #[test]
    fn game_scripts_reach_public_addresses_only() {
        use crate::runtime::security::{GAME, PLUGIN_IDENT};
        use rustudio_account::mock::{MockReply, MockServer};
        let server = MockServer::start(std::sync::Arc::new(|_| MockReply::json(200, "hello"))).unwrap();
        let port = server.base.rsplit(':').next().unwrap();
        for host in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]", "[::1]", "10.0.0.1", "192.168.0.1", "169.254.169.254"] {
            assert_eq!(
                ask_as(GAME, &format!("http://{host}:{port}/")),
                "false Request to private/reserved IP addresses is not allowed",
                "{host}"
            );
        }
        assert!(server.requests().is_empty(), "nobody connected");
        assert_eq!(ask_as(PLUGIN_IDENT, &format!("{}/", server.base)), "true hello");
    }

    /// Each hop of a redirect is checked. (127.0.0.1 stands for a public host.)
    #[test]
    fn a_redirect_to_a_private_address_is_refused() {
        use rustudio_account::mock::{MockReply, MockServer};
        let inner = MockServer::start(std::sync::Arc::new(|_| MockReply::json(200, "secret"))).unwrap();
        let to = inner.base.replace("127.0.0.1", "127.0.0.2");
        let outer = MockServer::start(std::sync::Arc::new(move |r| match r.path.as_str() {
            "/away" => MockReply::json(302, "").with_header("Location", &to),
            _ => MockReply::json(200, "public"),
        }))
        .unwrap();
        let agent = public_agent(ureq::Agent::config_builder(), |ip| ip == std::net::IpAddr::from([127, 0, 0, 1]));
        let get = |path: &str| {
            let req = Request { method: "GET".into(), url: format!("{}{path}", outer.base), headers: Vec::new(), body: None };
            send(&agent, req).map(|r| r.body)
        };
        assert_eq!(get("/here").unwrap(), b"public");
        assert_eq!(get("/away").unwrap_err(), PRIVATE_ADDRESS);
        assert!(inner.requests().is_empty());
    }

    #[test]
    fn local_test_user_internal_http_short_circuits() {
        let friends_req = Request {
            method: "GET".into(),
            url: "https://friends.roblox.com/v1/users/-1/friends/statuses?userIds=-1,-2".into(),
            headers: Vec::new(),
            body: None,
        };
        let resp = local_test_user_response(&friends_req).expect("negative uid friends/statuses");
        assert_eq!(resp.status, 200);
        let j: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(j["data"][0]["id"], -1);
        assert_eq!(j["data"][0]["status"], "NotFriends");
        assert_eq!(j["data"][1]["id"], -2);

        let real_friends = Request {
            method: "GET".into(),
            url: "https://friends.roblox.com/v1/users/12345/friends/statuses?userIds=67890".into(),
            headers: Vec::new(),
            body: None,
        };
        assert!(local_test_user_response(&real_friends).is_none());

        let profile_req = Request {
            method: "POST".into(),
            url: "https://apis.roblox.com/user-profile-api/v1/user/profiles/get-profiles".into(),
            headers: Vec::new(),
            body: Some(br#"{"userIds":[-1,-2],"fields":["names.displayName"]}"#.to_vec()),
        };
        let presp = local_test_user_response(&profile_req).expect("negative uid get-profiles");
        assert_eq!(presp.status, 200);
        let pj: serde_json::Value = serde_json::from_slice(&presp.body).unwrap();
        assert_eq!(pj["profileDetails"][0]["userId"], -1);
        assert_eq!(pj["profileDetails"][0]["names"]["displayName"], "Player1");
        assert_eq!(pj["profileDetails"][1]["userId"], -2);
        assert_eq!(pj["profileDetails"][1]["names"]["displayName"], "Player2");

        let real_profile = Request {
            method: "POST".into(),
            url: "https://apis.roblox.com/user-profile-api/v1/user/profiles/get-profiles".into(),
            headers: Vec::new(),
            body: Some(br#"{"userIds":[12345],"fields":["names.displayName"]}"#.to_vec()),
        };
        assert!(local_test_user_response(&real_profile).is_none());
    }
}
