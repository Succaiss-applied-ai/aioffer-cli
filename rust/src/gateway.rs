use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

pub struct Gateway {
    child: Child,
    socket: PathBuf,
    auth: String,
}
impl Gateway {
    pub fn start(root: &Path, dir: &Path, auth: String) -> Result<Self> {
        // 私有目录避免其他本地用户访问内部网关，也避免超出 macOS socket 路径长度。
        let temp = Path::new("/tmp").join(format!("aioffer-{:032x}", rand::random::<u128>()));
        fs::DirBuilder::new().mode(0o700).create(&temp)?;
        let socket = temp.join("ipc");
        let child = Command::new("node")
            .arg(root.join("rust/worker.mjs"))
            .arg(dir)
            .arg(&socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("请安装 Node.js 22+")?;
        let mut gateway = Self {
            child,
            socket,
            auth,
        };
        let mut greeting = String::new();
        BufReader::new(gateway.child.stdout.take().unwrap()).read_line(&mut greeting)?;
        ensure!(
            greeting.trim() == "ready",
            "网关启动失败，请先运行 aioffer doctor"
        );
        Ok(gateway)
    }
    pub fn request(
        &self,
        method: &str,
        path: &str,
        auth: &str,
        body: &[u8],
    ) -> Result<(u16, Vec<u8>)> {
        ensure!(
            matches!(method, "POST" | "GET" | "DELETE")
                && !path.contains(['\r', '\n', ' '])
                && !auth.contains(['\r', '\n']),
            "无效请求"
        );
        let mut stream = UnixStream::connect(&self.socket).context("本地网关不可用")?;
        stream.set_read_timeout(Some(Duration::from_secs(480)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        write!(
            stream,
            "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:19876\r\nAuthorization: {auth}\r\nX-Tenant-Id: local\r\nX-User-Id: local-user\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        let mut r = BufReader::new(stream);
        let mut line = String::new();
        r.read_line(&mut line)?;
        let code = line
            .split_whitespace()
            .nth(1)
            .context("网关未返回状态")?
            .parse()?;
        let mut length = None;
        loop {
            line.clear();
            ensure!(r.read_line(&mut line)? > 0, "网关响应中断");
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                length = Some(n.trim().parse::<usize>()?)
            }
        }
        let mut bytes = Vec::new();
        r.read_to_end(&mut bytes)?;
        ensure!(length.is_none_or(|n| n == bytes.len()), "网关响应不完整");
        Ok((code, bytes))
    }
    pub fn call(&self, name: &str, input: Value) -> Result<Value> {
        let (status, data) = self.request(
            "POST",
            &format!("/rpc/{name}"),
            &self.auth,
            &serde_json::to_vec(&input)?,
        )?;
        let value: Value = serde_json::from_slice(&data).context("网关返回格式错误")?;
        if status >= 400 {
            bail!("{}", value["message"].as_str().unwrap_or("网关操作失败"))
        }
        Ok(value)
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
        let _ = fs::remove_dir(self.socket.parent().unwrap());
    }
}
