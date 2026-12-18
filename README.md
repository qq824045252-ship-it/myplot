# MyPlot

Linux 原生桌面端工业/科学时序数据清洗、双时间轴对齐与分析标定工作台（纯 Rust + `gpui-kit 1.0` + `polars 0.55`）。

## 核心特性

- **流式多格式入库 (`crates/ingest`)**：支持多 Sheet `.xlsx`（`zip + quick-xml` 事件流，跳过 `styles.xml`，路径规范化）、GB 级 `.csv / .tsv / .txt`（UTF-8 / GB18030）与 `.parquet` 零转换挂载；前 50 行预检与表头/时间列自动探测，按 65,536 行分块写 ZSTD Parquet 缓存（导入峰值 `< 200 MB`）。
- **16 GB 内存红线与 M4 高速渲染 (`crates/viewport`, `crates/desktop`)**：按列投影加载到托管 `Arc<[f64]>` LRU 缓存（未勾选列不加载），M4 降采样 + 可调断采断线阈值（默认 `5×dt`），百万点交互流畅；支持双 Y1/Y2 轴按已勾选参数切换、P1~P99 抗尖峰量程、画布点选曲线单轴缩放与直接拖拽坐标轴槽。
- **底部 `X1 / X2` 双时间轴人工对齐**：支持跨天一键「起点对齐到 X1」、琥珀对齐轨直接拖动与 `±0.1s / ±1s` 微调、锁定联动，以及解锁改偏移时的旧派生快照保护与一键恢复/重算。
- **非破坏性数据清洗 (`crates/engine::clean`)**：原始 `raw/*.parquet` 永不改写；支持多选目标参数列，内置极小浮点归零（`|v| < ε`）、掐头去尾、上下界置空/截断、负值归零、滑动平均/中值/EMA、N·σ / k·IQR 尖峰剔除与衍生差分/变化率/梯形积分。
- **分步分析计算与插件热挂 (`crates/engine::calc`)**：内置温度补偿、累计比对（真实 Δt 梯形积分与一次/二次积分等价标定）、相关系数矩阵（Pearson/Spearman 慢表积分对齐）、偏差分析（死区保护与合格率），支持步骤链串联派生结果、`calc_presets.json` 预设与 `~/.config/myplot/plugins/` 外部脚本免编译热挂。
- **本地 UDS 控制面与 CLI (`crates/ipc`, `crates/cli`)**：`$XDG_RUNTIME_DIR/myplot/current.sock` 本地控制面与 `myplot-cli` 批处理工具，便于脚本与外部自动化集成。

## Workspace 结构

| Crate | 职责 |
| :--- | :--- |
| `crates/contract` | 全局类型契约、`SeriesKey`、`SessionState`、清洗/计算/插件/IPC 协议与原子写工具 |
| `crates/ingest` | 可插拔流式导入器、50 行预检、表头自动探测、指纹缓存 |
| `crates/engine` | 全仓唯一依赖 `polars` 的清洗流水线、4 大分析算法、预设与插件执行器 |
| `crates/viewport` | 托管 `Arc<[f64]>` LRU 缓存、M4 降采样、双轴坐标映射与十字光标二分查找 |
| `crates/desktop` | 基于 `gpui-kit 1.0` 的 Vulkan/GPU 桌面端工作台 |
| `crates/ipc` & `crates/cli` | Unix Domain Socket 控制面与 `myplot-cli` |

详细架构与设计规范见 [MYPLOT_SPEC.md](MYPLOT_SPEC.md)。

## 快速开始

```bash
# 运行全部单元测试与集成测试
cargo test --workspace

# 启动桌面端工作台（不带参数自动加载内置双源演示数据；也可直接传文件路径）
cargo run --bin myplot

# 使用 CLI 预检 / 入库 / 联调运行中的桌面端
cargo run --bin myplot-cli -- --help
cargo run --bin myplot-cli -- ctl ping
```
