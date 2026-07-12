# usage_esp32

原生 ESP-IDF 6.0.2 固件。ESP32-S3 连接 Wi-Fi，通过 UDP 39393 接收桌面端额度；30 秒没有合法快照时主动请求缓存，并显示在 SSD1306 128×64 OLED 上。

## 已验证硬件

- ESP32-S3-WROOM-1 开发板；
- SSD1306 128×64 I2C 黄蓝双色 OLED；
- 地址 `0x3C`（固件自动探测 `0x3C` 和 `0x3D`）；
- SDA `GPIO8`，SCL `GPIO9`；
- 当前实机通过 USB `COM5` 烧录验证。

### 接线

| OLED | ESP32-S3 GPIO | WROOM-1 模组焊盘 | ESP32-S3-DevKitC-1 J1 |
|---|---:|---:|---:|
| VCC | 3.3V | 2 | 1 或 2（`3V3`） |
| GND | GND | 1、40 或 41 | 22（`G`） |
| SDA | GPIO8 | 12 | 12（丝印 `8`） |
| SCL | GPIO9 | 17 | 15（丝印 `9`） |

模组焊盘编号不等于开发板排针编号。对 DevKitC-1，请优先按丝印 `8`、`9`、`3V3`、`G` 接线，不要把 SCL 插到 J1 第 17 针；J1 第 17 针是 GPIO11。

## 本地配置

复制模板：

```powershell
Copy-Item main\secrets_replace_me.h main\secrets.h
```

编辑 `main/secrets.h`：

```c
#define WIFI_SSID "你的Wi-Fi"
#define WIFI_PASSWORD "你的Wi-Fi密码"
#define APP_KEY_BASE64URL "base64url:复制桌面config.json中的完整app_key"
```

`secrets_replace_me.h` 可以提交；`secrets.h` 包含真实凭据，已被 `.gitignore` 排除。app key 解码后必须正好 32 字节，并与桌面端一致。

## 构建、烧录和监控

使用已安装的 ESP-IDF PowerShell 环境：

```powershell
cd E:\Dev\usage_watcher\usage_esp32
. 'C:\Espressif\tools\Microsoft.v6.0.2.PowerShell_profile.ps1'
idf.py set-target esp32s3
idf.py build
idf.py -p COM5 flash monitor
```

退出串口监控按 `Ctrl+]`。主要产物为：

```text
build\bootloader\bootloader.bin
build\partition_table\partition-table.bin
build\usage_esp32.bin
```

## 运行行为

- 使用 NVS 和 ESP-IDF Wi-Fi STA，断线后自动重连；
- 使用 SNTP `pool.ntp.org` 校准倒计时；NTP 未同步时倒计时显示 `--`；
- 监听 UDP 39393，验证 `CQUD` v1、`key_id` 和 AES-256-GCM；
- 使用桌面 `sid/seq` 和最近 8 个 nonce 拒绝重复包；
- 30 秒无合法快照时向自身 Wi-Fi 子网定向广播加密请求；
- 请求重试间隔为 3、6、12、30 秒，附加 0–500 ms 抖动；
- 收到匹配的 `no_snapshot` 时按桌面建议等待；
- 90 秒无新快照显示 `STALE`，5 分钟显示 `DESKTOP OFFLINE`；
- Wi-Fi、UDP 和 OLED 分别运行，不会因网络等待阻塞显示刷新。

## OLED 布局

黄蓝双色屏的颜色来自固定滤色层，软件不能逐像素选择黄色或蓝色：

- `y=0..15` 黄色区：仅显示 `CODEX` 与在线/过期状态；
- `y=16..63` 蓝色区：显示 5H、WK、百分比、倒计时和两条进度条；
- 5H 大字从 `y=16` 开始，避免跨越分色线；
- WK 行下移并与 5H 行保留间距，底部进度条位于 `y=59..63`。

状态页面包括 `BAD APP KEY`、`CONNECT WIFI`、`WAIT UDP`、`STALE` 和 `DESKTOP OFFLINE`。

## 启动日志与排错

正常启动应出现：

```text
oled: SSD1306 ready: SDA=GPIO8 SCL=GPIO9 address=0x3c
usage_esp32: encrypted UDP listener ready on port 39393
usage_esp32: Wi-Fi connected: 192.168.x.x
usage_esp32: quota snapshot received
```

常见问题：

| 日志/现象 | 处理 |
|---|---|
| `BAD APP KEY` | 重新复制桌面 `config.json` 的完整 `app_key`，再构建烧录 |
| `no OLED ACK at 0x3c/0x3d` | 检查 3.3V、共地、SDA GPIO8、SCL GPIO9，确认没有按错误排针序号连接 |
| `WAIT UDP` | 确认桌面端运行、两端 key 相同、处于同一 IPv4 子网，并允许 UDP 39393 |
| 百分比黄蓝各半 | 使用当前固件；旧布局让大字跨过了面板固定的第 16 行分色线 |
| 有百分比但时间为 `--` | 等待 SNTP 同步并检查网络能否访问 NTP |

## 主要源码

```text
main/main.c                 Wi-Fi、SNTP、UDP、状态机和 OLED 页面
main/quota_protocol.c/.h   CQUD v1、Base64URL、PSA AES-GCM
main/ssd1306.c/.h          I2C 探测、帧缓冲、字体和进度条
main/secrets_replace_me.h  无真实凭据的配置模板
```
