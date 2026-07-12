# ESP32 UDP 同步协议与实现

本文描述当前已经落地的桌面端与 ESP32-S3 通讯实现。代码分别位于 `usage_listener/src/udp` 和 `usage_esp32/main`。

## 数据流

```mermaid
sequenceDiagram
    participant C as Codex app-server
    participant D as usage_listener
    participant E as ESP32-S3
    C->>D: rateLimits read/updated
    D->>E: snapshot 定向广播（变化或 60 秒心跳）
    Note over E: 30 秒无合法快照
    E->>D: snapshot_request 定向广播
    D->>E: snapshot 单播或 no_snapshot
```

UDP 不取代 Codex 采集。桌面端始终是数据源，ESP32 请求只能取得桌面内存中的最后缓存，不能触发 Codex 刷新或执行其他远程控制。

## 配置

桌面 EXE 同目录 `config.json`：

```json
{
  "udp": {
    "enabled": true,
    "app_key": "base64url:43字符Base64URL密钥"
  }
}
```

ESP32 `main/secrets.h`：

```c
#define WIFI_SSID "..."
#define WIFI_PASSWORD "..."
#define APP_KEY_BASE64URL "base64url:与桌面完全相同的密钥"
```

app key 解码后必须正好 32 字节。配置错误时不会降级为明文。

## CQUD v1 包格式

所有整数长度字段使用网络字节序。单包最大 `512` 字节。

| 偏移 | 长度 | 字段 |
|---:|---:|---|
| 0 | 4 | ASCII `CQUD` |
| 4 | 1 | 版本，当前为 `1` |
| 5 | 1 | 类型：`1 snapshot`、`2 request`、`3 no_snapshot` |
| 6 | 8 | `key_id` |
| 14 | 12 | 随机 GCM nonce |
| 26 | 2 | JSON 明文/密文长度 |
| 28 | N | AES-256-GCM 密文 |
| 28+N | 16 | GCM tag |

`key_id` 是 `SHA-256("usage-listener/key-id/v1" || raw_key)` 的前 8 字节，用于快速忽略其他实例的包，不替代 GCM 认证。完整 28 字节头作为 AAD。

### snapshot

```json
{
  "sid": 305419896,
  "seq": 42,
  "sent": 1783785600,
  "stale": false,
  "h5": { "remain": 47.2, "reset": 1783790400 },
  "week": { "remain": 92.0, "reset": 1784383200 }
}
```

对主动请求的响应额外包含 `"reply": rid`。桌面端把剩余百分比归一化到 0.1%，只在 5H、周窗口和重置时间都完整时建立缓存。连接非 Live 或最后更新超过 90 秒时发送 `stale=true`。

### request

```json
{
  "sid": 123,
  "seq": 7,
  "rid": 987654321,
  "sent": 1783785600
}
```

### no_snapshot

```json
{
  "reply": 987654321,
  "retry_after": 5
}
```

## 桌面端发送与接收

### 广播

- 首次完整快照立即发送；
- 百分比、重置时间或 stale 状态变化时立即发送；
- 无变化时每 60 秒发送；
- 物理接口列表每 30 秒刷新；
- 为每个合格接口创建 socket，绑定接口本地 IPv4，发送至 `local_ip | ~netmask` 的 UDP 39393；
- 不使用全局 `255.255.255.255`。

### 网卡过滤

Windows 使用 `GetIfEntry2`，要求接口：

- 状态为 Up；
- 类型为 Ethernet 或 IEEE 802.11；
- 有物理地址；
- 标记为 HardwareInterface。

同时按名称排除 Loopback、Virtual、VMware、VirtualBox、Hyper-V、vEthernet、WSL、Docker、Tailscale、ZeroTier、WireGuard、OpenVPN、TAP/TUN 和 Hamachi。Linux/macOS 使用名称前缀启发式过滤，因此 Windows 是当前验证最充分的平台。

### 请求响应

- 监听 `0.0.0.0:39393`；
- 只接受源 IPv4 属于某个合格物理接口子网的请求；
- 必须通过 magic、版本、key_id 和 GCM 认证；
- 对 `(源 IP, request sid)` 要求 `seq` 严格递增；
- 同一源 IP 最多每 2 秒响应一次；
- 全局每秒最多响应 10 次；
- 响应 socket 绑定匹配物理接口的本地 IPv4，然后单播回请求源；
- 有缓存返回 snapshot，无缓存返回 `retry_after=5` 的 no_snapshot。

当前实现根据源地址所属子网选择响应接口，没有使用 `IP_PKTINFO/WSARecvMsg`。

## ESP32 行为

- Wi-Fi STA 获取 IP 后使用自身 IP 和 netmask 计算定向广播地址；
- 一个 socket 同时绑定和监听 UDP 39393，并用于发送 request；
- 每个包验证 CQUD 头、key_id、AES-GCM tag 和 JSON 字段范围；
- snapshot 的桌面 `sid/seq` 必须递增；
- 保存最近 8 个 nonce，拒绝重复 nonce；
- 收到任何合法 snapshot 后重新开始 30 秒计时；
- 超时后使用新 `rid` 请求，退避为 3、6、12、30 秒，并增加 0–500 ms 随机抖动；
- 收到匹配 reply 的 snapshot 后停止重试；
- 收到匹配的 no_snapshot 后按 `retry_after` 等待。

`sent` 当前作为协议元数据传递，不参与时钟窗口校验；重放防护依赖经过认证的 sid/seq 和 nonce。

## OLED 状态

| 条件 | 显示 |
|---|---|
| key 无效 | `BAD APP KEY` |
| Wi-Fi 未连接 | `CONNECT WIFI` |
| 已联网但无额度 | `WAIT UDP` 与本机 IP |
| 90 秒无快照或桌面标记 stale | 顶部 `STALE` |
| 5 分钟无快照 | `DESKTOP OFFLINE` |
| 正常 | 5H/WK 百分比、倒计时和进度条 |

黄蓝双色 OLED 的前 16 行为物理黄色区，固件只在那里显示标题和状态；额度内容全部位于蓝色区。

## 实机验证结果

当前硬件已经验证：

- ESP32-S3 从 `COM5` 成功烧录；
- OLED 在 `GPIO8/GPIO9` 探测到 `0x3C`；
- Wi-Fi 获取 `192.168.31.x/24` 地址；
- 桌面与 ESP32 key 匹配；
- ESP32 能持续接收广播快照；
- 30 秒无消息主动请求及桌面缓存响应链路可用。

具体构建和接线见 [`usage_esp32/README.md`](./usage_esp32/README.md)。
