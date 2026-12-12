use crate::gateway::Gateway;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub fn now() -> String {
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap()
}
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn uuid() -> String {
    let mut b = rand::random::<[u8; 16]>();
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    let s = format!("{:032x}", u128::from_be_bytes(b));
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    )
}
pub fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", uuid()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    Ok(result?)
}
pub struct Store {
    pub dir: PathBuf,
    pub writes: Mutex<()>,
    pub auth: String,
    key: String,
}
impl Store {
    pub fn open(dir: PathBuf) -> Result<Self> {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(dir.join("files"))?;
        let lock = dir.join("runtime.lock");
        if lock.try_exists()? {
            let pid = fs::read_to_string(&lock)?
                .parse::<i32>()
                .context("运行锁格式错误")?;
            // 端口已独占，只在内核确认旧进程不存在时回收锁。
            ensure!(
                pid > 0
                    && unsafe { libc::kill(pid, 0) } == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "已有实例运行或锁异常"
            );
            fs::remove_file(&lock)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(lock)?;
        write!(file, "{}", std::process::id())?;
        let mut s = Self {
            dir,
            writes: Mutex::new(()),
            auth: String::new(),
            key: String::new(),
        };
        let mut secrets = s.read("secrets", Value::Null)?;
        if secrets.is_null() {
            secrets = json!({"apiToken":sha(&rand::random::<[u8;32]>()),"signingSecret":sha(&rand::random::<[u8;32]>())});
            s.write("secrets", &secrets)?;
        }
        for k in ["apiToken", "signingSecret"] {
            ensure!(
                secrets[k]
                    .as_str()
                    .is_some_and(|t| t.len() == 64 && t.bytes().all(|c| c.is_ascii_hexdigit())),
                "本地凭据格式错误"
            )
        }
        s.auth = format!("Bearer {}", secrets["apiToken"].as_str().unwrap());
        s.key = secrets["signingSecret"].as_str().unwrap().to_owned();
        Ok(s)
    }
    pub fn read(&self, name: &str, default: Value) -> Result<Value> {
        match fs::read(self.dir.join(format!("{name}.json"))) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(default),
            Err(e) => Err(e.into()),
        }
    }
    pub fn write(&self, name: &str, v: &Value) -> Result<()> {
        atomic(
            &self.dir.join(format!("{name}.json")),
            &serde_json::to_vec_pretty(v)?,
        )
    }
    pub fn sign(&self, id: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_bytes()).unwrap();
        mac.update(format!("local-file:{id}").as_bytes());
        format!("{:x}", mac.finalize().into_bytes())
    }
    pub fn file(&self, id: &str, bytes: &[u8]) -> Result<String> {
        ensure!(
            valid_id(id.strip_suffix(".json").unwrap_or(id)),
            "无效文件编号"
        );
        atomic(&self.dir.join("files").join(id), bytes)?;
        Ok(format!(
            "http://127.0.0.1:19876/files/{id}?access={}",
            self.sign(id)
        ))
    }
    pub fn configure(&self, b: &Value, g: &Gateway) -> Result<Value> {
        let _lock = self.writes.lock().unwrap();
        let mut cfg = self.read("config", json!({}))?;
        if let Some(m) = b.get("model") {
            let mut model = m.clone();
            ensure!(model.is_object(), "模型参数格式错误");
            if model["apiKey"].as_str().unwrap_or_default().is_empty()
                && model["baseUrl"] == cfg["model"]["baseUrl"]
                && model["provider"] == cfg["model"]["provider"]
            {
                model["apiKey"] = cfg["model"]["apiKey"].clone();
            }
            cfg["model"] = g.call("validate", model)?;
        }
        if let Some(k) = b["mineruKey"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ensure!(k.len() <= 4096, "密钥过长");
            cfg["mineruKey"] = json!(k);
        }
        self.write("config", &cfg)?;
        Ok(json!({"ok":true}))
    }
    fn append(&self, key: &str, item: &Value) -> Result<()> {
        let mut list = self.read(key, json!([]))?;
        list.as_array_mut()
            .context("数据列表格式错误")?
            .push(item.clone());
        self.write(key, &list)
    }
    pub fn import(&self, b: &Value, g: &Gateway) -> Result<Value> {
        let name = b["name"]
            .as_str()
            .context("缺少文件名")?
            .replace(['/', '\\', '\r', '\n'], "_");
        ensure!(
            !name.is_empty() && name.chars().count() <= 200,
            "文件名无效"
        );
        let purpose = b
            .get("purpose")
            .map_or(Some("resume"), Value::as_str)
            .context("文件用途错误")?;
        ensure!(
            matches!(purpose, "resume" | "portrait" | "portfolio" | "other"),
            "文件用途错误"
        );
        let mime = match name
            .to_ascii_lowercase()
            .rsplit_once('.')
            .map(|(_, ext)| ext)
        {
            Some("pdf") => "application/pdf",
            Some("docx") => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("md" | "txt") => "text/plain",
            _ => bail!("文件格式不支持"),
        };
        let bytes = STANDARD.decode(b["data"].as_str().context("缺少文件")?)?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= 20 * 1024 * 1024,
            "文件不能为空且不能超过 20 MB"
        );
        let mut result = if purpose == "resume" {
            ensure!(
                b["allowExternalParsing"] == true,
                "请明确同意将简历发送给 MinerU 和所选模型"
            );
            g.call(
                "extract",
                json!({"data":b["data"],"name":name,"plain":mime=="text/plain"}),
            )?
        } else {
            Value::Null
        };
        let _lock = self.writes.lock().unwrap();
        let id = uuid();
        let url = self.file(&id, &bytes)?;
        let asset = json!({"assetId":id,"purpose":purpose,"name":name,"mediaType":mime,"sha256":sha(&bytes),"fileRef":url});
        if purpose != "resume" {
            self.append("extra-assets", &asset)?;
            return Ok(json!({"asset":asset}));
        }
        result["id"] = json!(uuid());
        result["createdAt"] = json!(now());
        result["confirmedAt"] = Value::Null;
        result["assets"] = json!([asset]);
        self.append("resumes", &result)?;
        Ok(result)
    }
    pub fn resume(&self, id: &str, confirmed: bool) -> Result<Value> {
        self.read("resumes", json!([]))?
            .as_array()
            .context("简历列表错误")?
            .iter()
            .find(|v| v["id"] == id && (!confirmed || v["confirmedAt"].is_string()))
            .cloned()
            .context("找不到简历，请先核对并确认资料")
    }
    pub fn confirm(&self, id: &str, b: &Value, g: &Gateway) -> Result<Value> {
        ensure!(b["confirmedByUser"] == true, "请先确认资料真实完整");
        let profile = g.call("profile", b["profile"].clone())?;
        let _lock = self.writes.lock().unwrap();
        let mut version = self.resume(id, false)?;
        if let Some(ids) = b.get("extraAssetIds") {
            let ids = ids.as_array().context("附件列表错误")?;
            ensure!(ids.len() <= 10, "最多 10 个附件");
            let assets = self.read("extra-assets", json!([]))?;
            for id in ids {
                let a = assets
                    .as_array()
                    .context("附件索引错误")?
                    .iter()
                    .find(|a| a["assetId"] == *id)
                    .context("附件不存在")?;
                version["assets"]
                    .as_array_mut()
                    .context("简历附件错误")?
                    .push(a.clone());
            }
        }
        version["id"] = json!(uuid());
        version["createdAt"] = json!(now());
        version["confirmedAt"] = json!(now());
        version["profile"] = profile;
        self.append("resumes", &version)?;
        Ok(version)
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let path = self.dir.join("runtime.lock");
        if fs::read_to_string(&path).ok() == Some(std::process::id().to_string()) {
            let _ = fs::remove_file(path);
        }
    }
}
