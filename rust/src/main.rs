mod applications;
mod catalog;
mod gateway;
mod server;
mod store;

use anyhow::{Context, Result, ensure};
use catalog::{Catalog, Filter, Search};
use clap::{Parser, Subcommand};
use std::{env, path::PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "aioffer-cli · 本地招聘投递助手（Rust）",
    subcommand_help_heading = "命令"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// 启动本机工作台
    Start {
        #[arg(long)]
        no_open: bool,
    },
    /// 离线查找岗位，多个关键词须同时命中
    Jobs {
        words: Vec<String>,
        #[arg(long, value_enum, default_value = "actionable")]
        capability: Filter,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long, default_value = "")]
        city: String,
        #[arg(long)]
        json: bool,
    },
    /// 校验内置岗位快照，检查工作台环境
    Doctor,
}

fn bridge_root() -> Result<PathBuf> {
    if let Some(root) = env::var_os("AIOFFER_BRIDGE_DIR") {
        return Ok(std::path::absolute(root)?);
    }
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("找不到仓库根目录")?
        .to_owned())
}
fn main() -> Result<()> {
    let cmd = Cli::parse()
        .command
        .unwrap_or(Command::Start { no_open: false });
    let catalog = Catalog::load()?;
    if let Command::Jobs {
        words,
        capability,
        city,
        offset,
        limit,
        json,
    } = cmd
    {
        ensure!((1..=1000).contains(&limit), "limit 范围为 1 至 1000");
        let result = catalog.search(
            &Search {
                q: words.join(" "),
                city,
                offset,
                capability,
            },
            limit,
        );
        if json {
            println!("{result}");
            return Ok(());
        }
        println!(
            "找到 {} 个岗位（快照 {}）",
            result["total"],
            result["exportedAt"].as_str().unwrap()
        );
        for job in result["items"].as_array().unwrap() {
            let text = |k: &str| job[k].as_str().unwrap_or_default();
            let city = job["locations"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join("、");
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                text("jobId"),
                text("companyName"),
                text("title"),
                city,
                job["capability"]["label"].as_str().unwrap(),
                text("applicationUrl")
            );
        }
        return Ok(());
    }
    let root = bridge_root()?;
    let dir = match env::var_os("AIOFFER_DATA_DIR").filter(|d| !d.is_empty()) {
        Some(d) => std::path::absolute(d)?,
        None => PathBuf::from(env::var_os("HOME").context("请指定 AIOFFER_DATA_DIR")?)
            .join(".aioffer-cli-rs"),
    };
    if let Command::Start { no_open } = cmd {
        return server::start(root, dir, catalog, no_open);
    }
    println!(
        "aioffer-cli Rust {}\n岗位快照：{} 条（SHA-256 校验通过）\n分类：{}\n企业：{}\n数据目录：{}",
        env!("CARGO_PKG_VERSION"),
        catalog.jobs.len(),
        catalog.manifest["capabilityCounts"],
        catalog.manifest["companyCounts"],
        dir.display()
    );
    let node = std::process::Command::new("node")
        .arg("-v")
        .output()
        .context("工作台需要 Node.js 22+")?;
    let version = String::from_utf8(node.stdout)?;
    ensure!(
        version
            .trim_start_matches('v')
            .split('.')
            .next()
            .unwrap_or("")
            .parse::<u32>()?
            >= 22,
        "工作台需要 Node.js 22+"
    );
    for f in [
        "rust/worker.mjs",
        "dist/gateway/sidecar.js",
        "web/dist/app.js",
        "node_modules/express/package.json",
        "extension/dist/manifest.json",
    ] {
        ensure!(
            root.join(f).is_file(),
            "缺少 {f}，请先在仓库根目录运行 pnpm install --frozen-lockfile 和 pnpm build"
        );
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("extension/dist/manifest.json"))?)?;
    println!(
        "Node.js {}\n插件协议版本：{}\n插件目录：{}",
        version.trim(),
        manifest["version"].as_str().unwrap_or("未知"),
        root.join("extension/dist").display()
    );
    Ok(())
}
