use crate::{
    catalog::{Catalog, Search},
    gateway::Gateway,
    store::{Store, valid_id},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Cursor, Read},
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tiny_http::{Header, Request, Response, Server};

const HOST: &str = "127.0.0.1:19876";
const ORIGIN: &str = "http://127.0.0.1:19876";
const MAX: u64 = 30 * 1024 * 1024;
const CSP: &str = "default-src 'self'; script-src 'self'; style-src-elem 'self'; style-src-attr 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
type Reply = Response<Cursor<Vec<u8>>>;
pub struct App {
    pub gateway: Gateway,
    pub store: Store,
    pub catalog: Catalog,
    root: PathBuf,
    providers: Value,
}
fn response(code: u16, mime: &str, data: Vec<u8>) -> Reply {
    let mut r = Response::from_data(data).with_status_code(code);
    for (k, v) in [
        ("Content-Type", mime),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("Content-Security-Policy", CSP),
    ] {
        r.add_header(Header::from_bytes(k, v).unwrap());
    }
    r
}
fn json_reply(code: u16, v: Value) -> Reply {
    response(
        code,
        "application/json; charset=utf-8",
        serde_json::to_vec(&v).unwrap(),
    )
}
fn error(code: u16, message: &str) -> Reply {
    json_reply(code, json!({"message":message}))
}
fn header(req: &Request, name: &'static str) -> String {
    req.headers()
        .iter()
        .filter(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
        .collect::<Vec<_>>()
        .join(",")
}
fn allowed_origin(origin: &str, device: bool) -> bool {
    matches!(origin, "" | ORIGIN | "http://localhost:19876")
        || (device
            && origin
                .strip_prefix("chrome-extension://")
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| (b'a'..=b'p').contains(&c))))
}
fn equal(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}
impl App {
    fn handle(&self, req: &mut Request) -> Result<Reply> {
        let target = req.url().to_owned();
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let method = req.method().as_str().to_owned();
        let device = path.starts_with("/automation/device-bridge/");
        if !matches!(header(req, "Host").as_str(), HOST | "localhost:19876")
            || !allowed_origin(&header(req, "Origin"), device)
        {
            return Ok(error(403, "拒绝非本机或跨站请求"));
        }
        if method == "OPTIONS" {
            return Ok(response(204, "text/plain", vec![]));
        }
        if method == "GET" {
            let asset = match path {
                "/" | "/index.html" => Some(("index.html", "text/html; charset=utf-8")),
                "/dist/app.js" => Some(("dist/app.js", "text/javascript; charset=utf-8")),
                "/dist/antd.css" | "/dist/app.css" => Some((&path[1..], "text/css; charset=utf-8")),
                _ => None,
            };
            if let Some((file, mime)) = asset {
                return Ok(response(
                    200,
                    mime,
                    fs::read(self.root.join("web").join(file))?,
                ));
            }
            if path == "/health" {
                return Ok(json_reply(
                    200,
                    json!({"ok":true,"mode":"local","jobs":self.catalog.jobs.len()}),
                ));
            }
            if let Some(id) = path.strip_prefix("/files/") {
                if !valid_id(id.strip_suffix(".json").unwrap_or(id))
                    || !equal(query, &format!("access={}", self.store.sign(id)))
                {
                    return Ok(error(403, "附件访问被拒绝"));
                }
                let mime = if id.ends_with(".json") {
                    "application/json"
                } else {
                    "application/octet-stream"
                };
                return Ok(match fs::read(self.store.dir.join("files").join(id)) {
                    Ok(bytes) => response(200, mime, bytes),
                    Err(_) => error(404, "未找到附件"),
                });
            }
        }
        let auth = header(req, "Authorization");
        if !device && !equal(&auth, &self.store.auth) {
            return Ok(error(401, "请使用终端显示的本地访问链接打开界面"));
        }
        if !matches!(method.as_str(), "GET" | "POST") {
            return Ok(error(405, "请求方法不支持"));
        }
        if req.body_length().is_some_and(|n| n > MAX as usize) {
            return Ok(error(413, "请求过大"));
        }
        let mut body = vec![];
        req.as_reader().take(MAX + 1).read_to_end(&mut body)?;
        if body.len() > MAX as usize {
            return Ok(error(413, "请求过大"));
        }
        if path.starts_with("/automation/") {
            // 只转发设备协议和已有批次操作。禁止透传创建接口、内部 RPC 和旧版路由。
            let parts = path.split('/').collect::<Vec<_>>();
            let batch = matches!(parts.as_slice(),["","automation","auto-apply","v1","batches",id,..] if !id.is_empty());
            if !(device || batch) || path.contains("..") || path.contains('\\') {
                return Ok(error(403, "请通过本地投递确认界面创建任务"));
            }
            let (code, bytes) = self.gateway.request(&method, &target, &auth, &body)?;
            return Ok(response(code, "application/json", bytes));
        }
        let b: Value = if body.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&body).context("JSON 请求格式错误")?
        };
        let mut status = 200;
        let parts = path.split('/').collect::<Vec<_>>();
        let result = match (method.as_str(), parts.as_slice()) {
            ("GET", ["", "api", "status"]) => {
                let cfg = self.store.read("config", json!({}))?;
                let model=cfg.get("model").filter(|m|m.is_object()).map(|m|json!({"provider":m["provider"],"baseUrl":m["baseUrl"],"model":m["model"],"configured":true}));
                json!({"mode":"local","dataDir":self.store.dir,"extensionPath":self.root.join("extension/dist"),"jobs":self.catalog.jobs.len(),"exportedAt":self.catalog.manifest["exportedAt"],"model":model,"mineruConfigured":cfg["mineruKey"].as_str().is_some_and(|s|!s.is_empty()),"providers":self.providers})
            }
            ("GET", ["", "api", "jobs"]) => {
                let mut search = Search::default();
                for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
                    match k.as_ref() {
                        "q" => search.q = v.into_owned(),
                        "city" => search.city = v.into_owned(),
                        "offset" => search.offset = v.parse().context("offset 必须为非负整数")?,
                        "capability" => {
                            search.capability =
                                serde_json::from_value(json!(v)).context("无效的投递能力筛选")?
                        }
                        _ => {}
                    }
                }
                self.catalog.search(&search, 30)
            }
            ("POST", ["", "api", "config"]) => self.store.configure(&b, &self.gateway)?,
            ("POST", ["", "api", "model", "test"]) => self.gateway.call("probe", json!({}))?,
            ("GET", ["", "api", "devices"]) => self.gateway.call("devices", json!({}))?,
            ("POST", ["", "api", "bootstrap"]) => self.gateway.call("bootstrap", json!({}))?,
            ("GET", ["", "api", "resumes"]) => self.store.read("resumes", json!([]))?,
            ("POST", ["", "api", "resumes", "import"]) => {
                let v = self.store.import(&b, &self.gateway)?;
                if v.get("asset").is_none() {
                    status = 201
                }
                v
            }
            ("POST", ["", "api", "resumes", id, "confirm"]) => {
                status = 201;
                self.store.confirm(id, &b, &self.gateway)?
            }
            ("POST", ["", "api", "preview"]) => self.attempt(b, false)?,
            ("POST", ["", "api", "attempts"]) => {
                status = 201;
                self.attempt(b, true)?
            }
            ("GET", ["", "api", "attempts"]) => self.history()?,
            ("POST", ["", "api", "batches", batch, "jobs", job, "confirm"]) => {
                ensure!(
                    b["confirmedByUser"] == true
                        && b["reviewHash"]
                            .as_str()
                            .and_then(|s| s.strip_prefix("sha256:"))
                            .is_some_and(|h| h.len() == 64
                                && h.bytes()
                                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))),
                    "请先核对页面并确认"
                );
                self.gateway.call(
                    "confirm",
                    json!({"batch":batch,"job":job,"hash":b["reviewHash"]}),
                )?
            }
            _ => return Ok(error(404, "接口不存在")),
        };
        Ok(json_reply(status, result))
    }
}

pub fn start(root: PathBuf, dir: PathBuf, catalog: Catalog, no_open: bool) -> Result<()> {
    let server = Server::http(HOST)
        .map_err(|_| anyhow::anyhow!("无法监听本机 19876 端口，请检查是否已启动"))?;
    let store = Store::open(dir)?;
    let gateway = Gateway::start(&root, &store.dir, store.auth.clone())?;
    let providers = gateway.call("providers", json!({}))?;
    let app = App {
        gateway,
        store,
        catalog,
        root,
        providers,
    };
    app.recover()?;
    let running = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&running);
    ctrlc::set_handler(move || flag.store(false, Ordering::Release))?;
    let url = format!("{ORIGIN}/#token={}", &app.store.auth[7..]);
    println!(
        "aioffer-cli 已启动，仅监听本机。\n访问链接（含本机访问凭据，请勿分享）：\n{url}\n插件目录：{}\n按 Ctrl+C 停止。",
        app.root.join("extension/dist").display()
    );
    if !no_open {
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if Command::new(program).arg(&url).status().is_err() {
            eprintln!("请手动打开上面的访问链接")
        }
    }
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while running.load(Ordering::Acquire) {
                    match server.recv_timeout(Duration::from_millis(200)) {
                        Ok(Some(mut req)) => {
                            let reply = app
                                .handle(&mut req)
                                .unwrap_or_else(|e| error(409, &e.to_string()));
                            let _ = req.respond(reply);
                        }
                        Ok(None) => continue,
                        Err(_) => break,
                    }
                }
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extensions_only_have_device_access() {
        let origin = "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(allowed_origin(origin, true));
        assert!(!allowed_origin(origin, false));
        assert!(!allowed_origin("https://example.org", true));
    }
}
