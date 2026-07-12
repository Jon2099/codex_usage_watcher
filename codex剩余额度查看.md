# Codex 剩余额度采集实现

## 结论

项目通过 Codex CLI 自带的实验性 `app-server` 查询额度，不抓取 ChatGPT/Codex 网页、不读取浏览器 Cookie，也不解析终端 `/status` 文本。

当前桌面端自己启动并管理一个独立子进程：

```text
codex -c service_tier="flex" app-server --listen stdio://
```

这是 Codex CLI 能力，不要求 Codex Desktop 保持打开。项目没有连接、注入或复用 Desktop 已启动的 app-server。

## 协议流程

stdin/stdout 使用一行一个 JSON 消息：

```text
initialize(id=1)
  ← initialize result
initialized
account/rateLimits/read(id=2)
  ← result.rateLimits
  ← account/rateLimits/updated（如果该独立进程收到推送）
```

程序读取：

- `primary.usedPercent`、`primary.resetsAt`：5 小时窗口；
- `secondary.usedPercent`、`secondary.resetsAt`：周窗口；
- `windowDurationMins`：保留在领域模型中；
- `rateLimitReachedType`：存在时合并保存。

UI 和 UDP 展示剩余值：

```text
remainingPercent = clamp(100 - usedPercent, 0, 100)
```

app-server 可能发送只包含一个窗口的稀疏更新，因此新消息缺失的窗口不会清空旧值。

## 为什么不能只依赖推送

独立启动的 app-server 与 Codex Desktop 不共享进程内会话状态，Desktop 中产生用量时，这个独立进程不一定立即收到 `account/rateLimits/updated`。当前实现组合了四条路径：

1. app-server 推送；
2. 每 30 秒低频读取；
3. 监听 `~/.codex/sessions` 和 `~/.codex/archived_sessions` 中 JSONL 的创建/写入事件，静默 2 秒后读取；
4. 手动刷新。

文件监听只把 session 活动当作“应该刷新额度”的信号，不解析对话内容，也不从 JSONL 推算 token 或额度。

## 生命周期和失败处理

- 初始化失败或 stdout 关闭时标记离线；
- 退避时间从 1 秒翻倍，最大 30 秒；
- 重连期间保留最后一份成功快照；
- 每次连接仅允许一个 `account/rateLimits/read` 在途；
- 用户关闭窗口时终止 app-server 子进程；
- Windows 使用 `CREATE_NO_WINDOW`，Release 本体使用 GUI subsystem。

## CLI 定位

Windows 搜索顺序：

1. `CODEX_CLI_PATH`；
2. `%ProgramFiles%\nodejs\codex.cmd`；
3. `%APPDATA%\npm\codex.cmd`；
4. `PATH` 中的 `codex`。

可以使用以下命令单独确认环境：

```powershell
codex --version
codex app-server --listen stdio://
```

## 合法与安全边界

- 使用本机已登录用户主动运行的 Codex CLI；
- app-server 只监听 stdio，不暴露网络端口；
- 不提取或转发 Codex 认证令牌；
- 不高频轮询，固定周期为 30 秒，并合并并发刷新；
- ESP32 请求只读取桌面内存缓存，不放大为 Codex 在线请求；
- 局域网传输的额度数据另行使用 AES-256-GCM 保护。

## 兼容性

app-server 仍是实验性接口，升级 Codex CLI 后应至少执行：

```powershell
cd E:\Dev\usage_watcher\usage_listener
cargo test
cargo clippy --all-targets -- -D warnings
```

如果方法或字段变化，主要适配位置为 `src/codex.rs::request_limits`、`apply_message` 和 `src/domain.rs`。

参考：

- [OpenAI Codex app-server README](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md)
- [桌面端运行文档](./usage_listener/README.md)
