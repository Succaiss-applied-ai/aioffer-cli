# aioffer-cli 的 Rust 版本

这是面向 macOS 和 Linux 的开发预览版。原版命令保持不变，两个版本共用这个仓库的岗位快照、中文工作台、模型适配器、投递网关和 Chrome 扩展。

## 离线搜索

在仓库根目录执行以下命令。使用支持 2024 edition 的近期稳定版 Rust，开发时使用 Rust 1.95。

```sh
cd rust
cargo build --release --locked
./target/release/aioffer jobs Rust --city 上海 --limit 5
./target/release/aioffer jobs 后端 开发 --city 北京 --offset 30 --json
./target/release/aioffer jobs --capability auto
```

编译时嵌入 ../data 下的快照及清单，搜索时不依赖 Node.js。更换快照后请重新编译。程序会验证 SHA-256、岗位编号、分类及企业总数。实际开放情况以招聘网站为准。

多关键词必须同时命中岗位名、公司名或描述，城市按子串筛选。默认每页 30 条，命令行允许 1 至 1000 条。JSON 的 total 是命中数量，capabilityCounts 和 companyCounts 是全库统计。

| --capability | 含义 |
| --- | --- |
| actionable | 默认，免登录或需登录岗位 |
| auto | 免登录，可选自动或半自动 |
| assisted | 需本人登录，只允许半自动 |
| unverified | 登录要求未知 |
| unavailable | 不可投递 |
| all | 全部岗位 |

## 本地工作台

在仓库根目录安装依赖并构建，完整工作台还需要 Node.js 22+ 和 pnpm。

```sh
pnpm install --frozen-lockfile
pnpm build
cd rust
cargo build --release --locked
./target/release/aioffer doctor
./target/release/aioffer start
```

可用 `start --no-open` 禁止自动打开。macOS 完成构建后也可双击本目录的「启动工作台.command」。程序只监听 `127.0.0.1:19876`，请先停止占用该端口的服务。按 Ctrl+C 退出。访问链接含本机令牌，请勿分享。

在 Chrome 开启开发者模式，加载仓库根目录下的 `extension/dist`。扩展有网页访问和调试权限，请核对路径。通过工作台设置连接插件并配置模型。参阅[模型说明](../docs/providers.md)及[操作指南](../docs/usage.md)。如果移动可执行文件，请通过 `AIOFFER_BRIDGE_DIR` 指向已构建的仓库根目录。

## 使用限制

- 默认数据目录为 `~/.aioffer-cli-rs`，可用 `AIOFFER_DATA_DIR` 指定其他目录。与原版默认目录分开，不自动迁移任务或跨目录防重。切换版本前请先核对历史任务。
- 配置、明文 API Key、简历和任务记录保存在本机。请勿公开数据目录或附件链接。导入简历须明确授权，TXT、Markdown 文本会发送到配置的模型，PDF、DOCX 文件需先经 MinerU 解析。填写网页时可能向招聘网站传输资料，模型可能收到截图。
- 半自动每次一个岗位，提交前绑定页面回读哈希并逐岗确认。自动模式需要单独授权最终提交，协议勾选独立授权。结果不明时不自动重投。停止任务不能撤销已提交的申请。
- 当前自动化测试使用模拟模型和设备，未验证真实网站投递。原版的实站验收结果不能直接用于 Rust 版。部分输入错误提示和 HTTP 状态码可能与原版不同。

## 代码与测试

Rust 负责 CLI、HTTP、搜索、文件签名与存储、资料确认、批次授权、防重和重启恢复。worker.mjs 通过私有 Unix 套接字复用 Node.js 网关、设备协议、模型和 MinerU 模块。vendor/tiny_http 包含 0.12.0 的源码和许可，本地补丁取消了小请求体预读，让退出流程等待已接收的请求完成。

构建工作台后，在 rust 目录依次运行。后两项需 19876 端口空闲，使用临时数据目录，不会认领浏览器命令或向企业提交申请。

```sh
cargo fmt --check
cargo test --release --locked
cargo clippy --release --locked --all-targets -- -D warnings
node tests/parity.mjs
node tests/workflow.mjs
node tests/lifecycle.mjs
```
