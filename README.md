<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="112" height="112" alt="声屿 Sonora 应用图标">
</p>

<h1 align="center">声屿 · SONORA</h1>

<p align="center">Windows 本地音乐播放器，基于 Tauri 2 + Rust。音频解码、DSP 与网络投送在 Rust 侧完成，界面为无构建步骤的原生 ESM，由 WebView2 直接加载。</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows%20x64-blue" alt="平台">
  <img src="https://img.shields.io/badge/stack-Tauri%202%20%2B%20Rust-24b47e" alt="技术栈">
  <img src="https://img.shields.io/badge/version-0.7.0-blue" alt="版本">
  <img src="https://img.shields.io/badge/license-MIT-green" alt="许可">
  <a href="https://github.com/xueLan-io/sonora-extras"><img src="https://img.shields.io/badge/components-sonora--extras-6f42c1" alt="外置组件"></a>
</p>

## 截图

| 音乐库 | 播放页 | 均衡器 |
|:--:|:--:|:--:|
| ![音乐库](docs/screenshots/library.png) | ![播放页](docs/screenshots/now-playing.png) | ![均衡器](docs/screenshots/equalizer.png) |

## 功能

播放控制、播放模式、歌单、队列、搜索、收藏、批量管理等属于常规能力，这里不再展开。以下只列实现上比较有特点的部分。

| 模块 | 说明 |
| --- | --- |
| 音乐库 | 递归扫描本地文件夹，读取标签与封面；SHA-256 指纹跟踪文件移动和改名；支持 CUE 分轨、ReplayGain、标签写回与失效路径修复；重复与多版本自动合并；无损 / Hi-Res / DSD 等音质徽章 |
| 音频输出 | symphonia 解码；DSF/DFF 经 4 级 CIC 转 PCM；WASAPI 独占与多采样率协商，独占与否只在播放前、切换设备与开关时决定，设备不可用时落共享模式并如实显示原因 |
| DSP 与 EQ | 十段 ISO 均衡器、无缝播放、最长 12 秒交叉淡入、WSOLA 变速（0.25×–4×）、AB 循环、睡眠定时；通用预设与设备曲线同源，按输出设备名自动套用校正曲线（内置 realme Buds T310、森海塞尔 HD 400U），曲线可存可导入导出 |
| 歌词 | 内嵌歌词及外挂 LRC/YRC/QRC/TTML/KRC；逐字、双语、翻译跟随已唱渐变、每曲延迟、点击跳转；独立桌面歌词窗口；在线搜索与下载由外置插件提供 |
| 界面 | 深色、浅色与自定义主题，封面、大字、唱片、彩胶、光晕、信笺六种播放页背景，雾屿 / 落川 / 星轨缓慢流动并跟随封面取色，FFT 频谱；Win11 风格右键菜单、单屏新手引导、侧边栏分页自定义、托盘快捷面板 |
| 壁纸 | Wallpaper Engine 创意工坊导入：video 用原生静音循环、picture 走随心换背景；scene 解包 `scene.pkg` 与 TEXV0005 纹理后用 WebGL2 实时渲染分层图层、鼠标视差与时间动画，粒子等复杂效果按能力降级并明示 |
| 网络与投送 | DLNA/SSDP 发现与 AVTransport 投送，内置 HTTP Range 服务；SMB 共享挂载后入库 |
| 分享与导出 | 歌单文本清单与分享图（封面、简介、逐曲信息，可含水印），收听排行与单曲次数分享图，MV 当前帧设为封面，片段导出（WAV/MP3/FLAC/AAC-LC ADTS，不重编码） |
| 视频与其他 | MV 绑定与 libmpv 播放、应用内小窗与全屏、便携模式、应用内更新与版本更新页、硬件加速开关 |

## 状态与限制

- 仅在 Windows x64 构建和验证，其他平台未验证。
- DFF 与真实 DSD 设备听感尚未验收；多声道音频不会混成双声道输出。
- 无缝播放、交叉淡入、WASAPI 独占下的蓝牙与设备热插拔仍需在真实设备上验证。
- 内置设备曲线依据公开听感评价整理，不是实验室实测，按自己耳朵微调；scene 壁纸的粒子、自定义着色器与脚本效果只能降级近似，不保证与 Wallpaper Engine 一致。
- 在线歌词/封面与本地音乐解密是独立分发的外置组件，见 [sonora-extras](https://github.com/xueLan-io/sonora-extras)；组件缺失时相关入口会提示并停用，其余功能不受影响。

## 下载与更新

从 [Releases](https://github.com/xueLan-io/sonora/releases) 下载 Windows x64 便携包，解压后运行 `Sonora.exe`。同级放置 `portable.flag` 时，程序数据和 WebView 缓存写入同级 `data`；没有该文件时使用系统应用数据目录。

0.5.0 起可在应用内导入 `.sonora-update.zip` 原地更新；更早版本需要完整便携包。从 0.6.0 起，升级后首次启动会打开版本更新页说明本版变化，之后可在 设置 → 格式与帮助 重看。升级路线、版本同步与禁止事项见 [升级流程规范](docs/升级流程规范.md)。

## 外置组件

在线歌词/封面插件与本地音乐解密后台独立维护，不随核心包分发：

- 仓库：[xueLan-io/sonora-extras](https://github.com/xueLan-io/sonora-extras)
- 发布包：`sonora_plugins.dll`、`Sonora-<版本号>-qkkdecrypt-win64.zip`
- 核心缺少组件时相关入口置灰并提示，播放、资料库、DSP、投送等功能不受影响

安装、校验与从源码构建的说明见该仓库 README；插件作者请阅读 [插件 SDK 文档](docs/插件%20SDK%20文档.md)（ABI v2、C 导出符号、JSON 信封与能力清单）。

## 开发

```bash
# 依赖：Rust 1.82+、Node 18+、WebView2 运行时（Windows 自带）
npm install
npm run tauri dev      # 开发运行
npm run tauri build    # 构建发布程序与 NSIS 安装包

cd src-tauri && cargo test --offline
cd .. && npm test
```

构建缓存统一使用 `src-tauri/target/`；需要清理时运行 `npm run clean:build`。前端源码在 `app/`，`scripts/stage-frontend.mjs` 会在构建时暂存到缓存目录，不要编辑暂存副本。

需要隔离数据时，给不带 `portable.flag` 的程序副本设置 `SONORA_DATA_DIR` 后启动。

## 架构

```
src-tauri/src/
├── audio/      # 解码、重采样、DSD、EQ、WASAPI、队列、交叉淡入
├── library/    # 扫描、标签、CUE、封面、修复
├── db/         # redb 曲目/歌单/设置，SQLite 统计与事件
├── lyrics/     # LRC/YRC/QRC/TTML/KRC 解析与持久化
├── dlnacast/   # DLNA 发现、AVTransport、HTTP Range
├── video/      # libmpv 视频
└── commands/   # Tauri 命令层

app/            # 原生 ESM 前端（index.html / styles.css / js/）
```

数据流：解码线程 → SPSC 环形缓冲 → cpal 输出回调（EQ/音量/AB 循环）→ 频谱线程 → 共享状态 → 前端轮询。

## 数据与网络

- 默认只访问本地文件；使用 DLNA、SMB 或在线歌词/封面时才访问局域网或网络服务。
- SMB 凭据从环境变量读取，不写入设置或源码。
- 在线歌词搜索会向对应服务发送歌名与艺术家。

## 第三方组件

第三方组件许可见 [app/THIRD-PARTY-NOTICES.md](app/THIRD-PARTY-NOTICES.md)，发布包内的完整清单与许可文本在 `licenses/`。FFmpeg 使用自行构建的版本，对应源码与重建脚本随 `media/FFmpeg-corresponding-source.zip` 提供。

## 许可

本项目采用 [MIT License](LICENSE)。第三方组件仍适用各自许可；音乐、歌词、封面、视频等内容的权利归原权利人，不在本项目许可范围内。

变更记录见 [CHANGELOG](CHANGELOG.md)。
