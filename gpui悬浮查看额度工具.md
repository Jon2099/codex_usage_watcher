# 桌面额度悬浮窗实现说明

> 文件名保留了早期 GPUI 方案的名称。当前代码已经完全迁移到 `eframe/egui 0.35 + WGPU`，项目中没有 GPUI 依赖，也不再使用圆形窗口或圆形进度环。

## 当前效果

设计参考图为 [`egui矩形额度悬浮窗设计-v3-小尺寸.png`](./egui矩形额度悬浮窗设计-v3-小尺寸.png)。实际窗口由 `usage_listener/src/main.rs` 直接使用 egui Painter 绘制。

| 属性 | 当前值 |
|---|---|
| 逻辑尺寸 | `248 × 104` |
| 渲染器 | WGPU |
| 背景 | 不透明深色 `rgb(17,20,26)` |
| 系统标题栏 | 无 |
| 调整大小 | 禁止 |
| 任务栏图标 | 隐藏 |
| 窗口层级 | Always-on-top |
| 拖动 | 顶部左侧 `198 × 28` 区域调用 `ViewportCommand::StartDrag` |

## 布局

```text
┌──────────────────────────────────────────┐
│ ●  CODEX                         ↻    × │  28 px
├──────────────────────────────────────────┤
│ 5H      47%    ━━━━━━━       1h12m·19:17│
├──────────────────────────────────────────┤
│ WEEK    92%    ━━━━━━━       6d20h·14:17│
└──────────────────────────────────────────┘
```

- `5H` 和 `WEEK` 为 12 px；
- 百分比为 17 px；
- 右侧倒计时和重置时间为 11 px；
- 5H 绿色，周额度蓝色；
- 进度条表达“剩余额度”，不是已使用额度；
- `remaining = clamp(100 - usedPercent, 0, 100)`；
- 顶部按钮为自绘图标，不使用系统标题栏按钮；
- Release 窗口和 app-server 子进程均不会创建控制台窗口。

## 状态与刷新

| 状态 | 指示灯 |
|---|---|
| `Live` | 绿色 |
| `Connecting` | 黄色 |
| `Offline` | 红色 |

界面每秒重绘一次，因此倒计时会持续变化。后台额度更新通过 crossbeam channel 传给 UI；渲染线程不执行 app-server I/O、文件监听或 UDP 网络操作。

刷新来源包括：

- 启动读取；
- app-server `account/rateLimits/updated`；
- 30 秒周期读取；
- Codex session JSONL 变化后 2 秒防抖读取；
- 用户点击刷新。

同一时刻最多存在一个额度读取请求；重复刷新会合并成一次补发。

## 窗口透明度问题的最终处理

早期圆形透明窗口在 Windows 上出现宿主矩形、边缘锯齿和变形。当前方案不再依赖透明合成：

- `with_transparent(false)`；
- 使用固定不透明矩形背景；
- 使用 WGPU；
- 通过 egui 矢量绘制圆角描边、文字和图标。

这样避免了不同显卡驱动与窗口合成器对透明无边框窗口支持不一致的问题。

## 代码分层

```text
main.rs       只负责 viewport、绘制、输入和状态展示
codex.rs      app-server、session 监听、刷新合并和重连
domain.rs     额度字段、剩余百分比、重置时间与倒计时
config.rs     config.json
udp/          加密广播及 ESP32 请求响应
```

完整运行说明见 [`usage_listener/README.md`](./usage_listener/README.md)。
