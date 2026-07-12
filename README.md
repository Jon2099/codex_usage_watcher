# Codex Usage Watcher

本项目在桌面悬浮窗和 ESP32-S3 OLED 上显示 Codex 的 5 小时额度、周额度及重置时间。当前实现由两个独立程序组成：

| 目录 | 技术栈 | 作用 |
|---|---|---|
| `usage_listener` | Rust 2024、eframe/egui 0.35、WGPU | 从 Codex CLI 读取额度、显示桌面悬浮窗、通过加密 UDP 同步额度 |
| `usage_esp32` | ESP-IDF 6.0.2、FreeRTOS、lwIP、PSA Crypto | 连接 Wi-Fi、接收或主动请求额度、驱动 SSD1306 128×64 OLED |

```mermaid
flowchart LR
    CLI["Codex CLI app-server"] --> Desktop["usage_listener"]
    Logs["~/.codex session JSONL"] --> Desktop
    Desktop --> UI["egui 悬浮窗"]
    Desktop <-->|"CQUD v1 / AES-256-GCM / UDP 39393"| ESP["ESP32-S3"]
    ESP --> OLED["SSD1306 OLED"]
```

## 已验证环境

- Windows 11；
- Codex CLI，可执行 `codex app-server --listen stdio://`；
- Rust stable；
- ESP32-S3-WROOM-1，USB 串口为 `COM5`；
- ESP-IDF `v6.0.2`；
- SSD1306 128×64 黄蓝双色 OLED，I2C 地址 `0x3C`；
- Wi-Fi、加密 UDP、30 秒主动请求和 OLED 显示均已在实机验证。

## 快速开始

桌面端：

```powershell
cd E:\Dev\usage_watcher\usage_listener
cargo test
cargo build --release
.\target\release\usage_listener.exe
```

构建会在 EXE 同目录生成默认开启 UDP 的 `config.json`，并生成随机 32 字节 app key。

ESP32 端：

```powershell
cd E:\Dev\usage_watcher\usage_esp32
Copy-Item main\secrets_replace_me.h main\secrets.h
# 编辑 secrets.h：填写 Wi-Fi，并复制桌面 config.json 中的 app_key
. 'C:\Espressif\tools\Microsoft.v6.0.2.PowerShell_profile.ps1'
idf.py build
idf.py -p COM5 flash monitor
```

## 文档导航

- [桌面端使用与构建](./usage_listener/README.md)
- [ESP32 固件使用与接线](./usage_esp32/README.md)
- [Codex 额度采集实现](./codex剩余额度查看.md)
- [桌面悬浮窗实现说明](./gpui悬浮查看额度工具.md)
- [UDP 与 ESP32 协议说明](./esp32展示.md)

## 安全边界

- 不抓取 ChatGPT 网页，不读取浏览器 Cookie；
- app-server 只通过本机 stdio 启动；
- 局域网数据使用 AES-256-GCM 认证加密；
- UDP 只选择活动的物理 Ethernet/Wi-Fi，并过滤常见 VPN、虚拟机和容器接口；
- `usage_esp32/main/secrets.h` 包含真实 Wi-Fi 和 app key，已加入 `.gitignore`，不得提交。
