# usage_listener

`usage_listener` 是当前桌面端实现：使用 Rust、eframe/egui 0.35 和 WGPU 显示 Codex 额度，并通过加密 UDP 向 ESP32-S3 同步最后一份完整快照。Windows Release 使用 GUI 子系统，不会弹出控制台窗口。

## 界面

- 固定逻辑尺寸 `248 × 104`；
- 不透明深色矩形、圆角描边、无系统标题栏；
- 顶部左侧状态灯，右侧为刷新和关闭按钮；
- 顶部空白区域支持拖动；
- 两行分别显示 `5H`、`WEEK`、剩余百分比、横向进度条、倒计时和本地重置时间；
- 5 小时使用绿色，周额度使用蓝色；
- 状态灯：绿色为在线、黄色为连接中、红色为离线。

## 额度采集

程序自己启动以下子进程，不连接或注入 Codex Desktop 的内部进程：

```text
codex -c service_tier="flex" app-server --listen stdio://
```

同步策略：

1. 完成 `initialize` / `initialized` 握手；
2. 启动后调用 `account/rateLimits/read`；
3. 接收 `account/rateLimits/updated`；
4. 每 30 秒主动读取一次；
5. 递归监听 `CODEX_HOME`（默认 `~/.codex`）中的 `sessions` 和 `archived_sessions` JSONL，写入停止 2 秒后读取一次；
6. 刷新按钮立即调度读取；已有请求进行时只保留一次待补发请求；
7. app-server 退出后按 1、2、4、8、16、30 秒退避重连，并保留最后快照。

Windows 查找 Codex CLI 的顺序为 `CODEX_CLI_PATH`、`%ProgramFiles%\nodejs\codex.cmd`、`%APPDATA%\npm\codex.cmd`，最后回退到 `PATH`。

## 构建与运行

```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
.\target\release\usage_listener.exe
```

当前测试覆盖额度换算、稀疏更新合并、session 文件识别、配置默认值、网卡过滤、协议加解密、错误密钥、篡改检测和请求重放。

调试日志：

```powershell
$env:RUST_LOG = 'usage_listener=debug'
cargo run
```

## config.json

`build.rs` 在目标配置目录生成配置：

```text
target\debug\config.json
target\release\config.json
```

运行时若 EXE 同目录缺少文件，也会创建。默认配置如下，实际 key 由系统安全随机源生成：

```json
{
  "udp": {
    "enabled": true,
    "app_key": "base64url:43字符的Base64URL密钥"
  }
}
```

- 普通增量构建不会覆盖已有文件；
- `cargo clean` 后重新构建会生成新 key；
- 可通过 `USAGE_LISTENER_CONFIG` 指向其他 JSON 文件；
- 修改配置后需要重启桌面端；
- ESP32 的 `APP_KEY_BASE64URL` 必须与这里的完整 `app_key` 完全一致。

## UDP 行为

- 端口：`39393`；
- 完整且有效的 5H/周快照首次出现或内容变化时立即广播；
- 无变化时每 60 秒发送心跳快照；
- 网卡列表每 30 秒刷新；
- 每个合格物理网卡绑定自身 IPv4，发送到该子网定向广播地址，不使用 `255.255.255.255`；
- 接收 ESP32 的认证请求后只返回内存缓存，不触发 Codex 在线读取；
- 同一源地址最多每 2 秒响应一次，全局每秒最多响应 10 次；
- 无缓存时返回 `no_snapshot`，建议 5 秒后重试。

Windows 防火墙需要允许本程序在专用网络上的 UDP 39393 入站。详细包格式见[协议文档](../esp32展示.md)。

## 主要源码

```text
src/main.rs             egui 窗口、绘制、交互
src/codex.rs            app-server 生命周期、读取、推送和 session 监听
src/domain.rs           额度领域模型、剩余值与倒计时
src/config.rs           JSON 配置定位、创建和随机 key
src/udp/mod.rs          广播、缓存、请求响应和限频
src/udp/interfaces.rs   物理网卡识别与子网计算
src/udp/protocol.rs     CQUD v1 与 AES-256-GCM
build.rs                构建目录 config.json 生成
```

## 已知边界

- app-server 是 Codex CLI 的实验性接口，升级 CLI 后需要重新执行测试；
- 独立 app-server 不一定收到 Codex Desktop 进程内的全部即时活动，因此实现同时使用 30 秒读取和 session 文件变化触发；
- UDP 配置只在启动时读取，目前没有热重载。
