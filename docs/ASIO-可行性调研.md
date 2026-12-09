# ASIO 可行性调研

日期：2026-12-08。状态：调研结论，未实施。范围：Windows x64，声屿 0.6.x（WASAPI 共享 + WASAPI 独占 + Bit-Perfect 现状）。

本文只回答「能不能做、代价多大、值不值得做」，不写实现代码，也不改动 `src-tauri/src/audio/`。
结论基于三部分：仓库内现有输出实现、Steinberg 官方 ASIO 许可页面、`cpal` / `asio-sys` 的公开文档。所有外链见文末。

## 0. 结论摘要

**建议：现阶段不做（条件做）。**

- 技术上可行：ASIO 宿主侧只需要 SDK 头文件与 `asio.cpp`，驱动在运行时按注册表枚举、动态加载，不需要链接任何厂商 DLL。Rust 生态有现成绑定（`asio-sys`，Apache-2.0），`cpal` 也自带 `asio` feature。
- 法律上是**整条链路的关键约束**：ASIO SDK 从 2025-10 起提供 GPLv3 版本，但 GPLv3 与项目的 MIT 声明不能混在一个发布二进制里；继续走 Steinberg 的**专有许可**可以发布二进制，但不能把 SDK 源码放进仓库或随包分发。这条路径可行，但需要显式接受 Steinberg 协议，且不能"构建时静默下载 SDK"。
- 产品收益边际：声屿是播放器，不是录音/监听工作站。Bit-Perfect、设备格式协商、多声道直达、采样率跟随这些"发烧需求"已经被 WASAPI 独占覆盖；ASIO 真正多出来的是更低延迟（播放场景无感）与专业接口的驱动稳定性。
- 代价不小：独立的输出后端（不能复用现有的 `IAudioClient` 会话与避让逻辑）、构建链多一套 LLVM + MSVC + SDK、设备命名空间与 WASAPI 不通用、热插拔/占用检测缺失、许可与第三方声明要单独维护。

**条件**：出现可复现的专业声卡用户诉求（WASAPI 独占在该设备上稳定失败，或需要 >8 声道 / 硬件 DSD 直出），并且法务路径（专有许可 + 不随包分发 SDK）确认后，再按第 6 节的最小范围做。

## 1. 现状基线：WASAPI 独占已经做到哪一步

先把"已有能力"钉清楚，才能判断 ASIO 的增量。

| 能力 | 现状实现 | 位置 |
| --- | --- | --- |
| 共享输出 | cpal/WASAPI 共享，统一 48 kHz 立体声，交给 Windows 混音器 | `src-tauri/src/audio/output.rs` |
| 独占输出 | 直接 `IAudioClient` 独占，按候选表协商采样率与 PCM 容器 | `src-tauri/src/audio/wasapi_exclusive.rs` |
| 采样率跟随源 | `choose_session_rate`：源采样率设备支持就整会话跑该采样率，否则取最近回退率只重采样一次 | `src-tauri/src/audio/device_session.rs:15` |
| Bit-Perfect 判定 | `exclusive && stream.is_some() && negotiated_rate == Some(rate)` | `src-tauri/src/audio/device_session.rs:262` |
| 多声道直达/下混 | 独占按设备原生布局与源布局取较小者；不支持的环绕格式退回立体声并提示 | `src-tauri/src/audio/device_session.rs:141` |
| 独占失败回退 | 失败落共享，**不写回**用户的独占设置；不自动重试 | `docs/WASAPI独占杂音修复实施记录.md`、`device_session.rs` |
| 独占让出/避让 | 枚举端点上其他进程的活跃渲染会话，避免把别人静音 | `wasapi_exclusive.rs:551` |
| DSD | DSF/DFF 解码为 PCM（4 级 CIC 抽取），再走普通 PCM 输出 | `src-tauri/src/audio/dsd.rs` |

也就是说：**"绕开 Windows 混音、按源采样率直出、Bit-Perfect 标记"这三件事，WASAPI 独占已经做完**。ASIO 不是补这个缺口。

## 2. 依赖链与许可

### 2.1 ASIO SDK 的许可现状

- Steinberg 官方开发者页面（2025-10 之后）明确：ASIO 技术以 **GPLv3** 形式开源提供；同时 FAQ 写明"已有产品可以继续使用专有许可""如果产品按 GPLv3 发布（含源码披露）可以切换到 GPLv3"。
- 商标不随 GPL 授权：`ASIO` 名称与 logo 是 Steinberg 的商标。**不能把 "ASIO" 或其派生词放进公司名/产品名**；只能在关于页、文档、产品网站这类明确语境里说明"支持 ASIO"。logo 必须原样使用并遵守 SDK 内的使用指南。

对声屿（MIT）的含义：

1. **不能直接采用 GPLv3 版 SDK。** 一旦发布二进制里链接了 GPLv3 代码，整个分发物就要按 GPLv3 提供对应源码；这与仓库的 MIT 声明、以及现有的第三方声明体系冲突。除非项目整体改许可，否则这条路直接排除。
2. **专有许可路径可行**：接受 Steinberg 的 ASIO SDK 许可，发布编译后的二进制；**不分发 SDK 源码**。这是多数闭源/宽松许可音频软件的做法。
3. 采用专有许可时要注意两件事：
   - 不能把 SDK 目录提交进仓库，也不能打进便携包或更新包；它只应存在于构建机的 `CPAL_ASIO_DIR`。
   - `cpal` / `asio-sys` 的构建脚本在未设置 `CPAL_ASIO_DIR` 时**会自动从 Steinberg 下载 SDK**——这相当于让 CI 代替开发者接受许可。正式构建必须显式提供 SDK 路径，并把许可证文本/版本记进构建记录。
4. 若将来真的发货，`THIRD-PARTY-NOTICES.md` 与"格式与帮助"页需要新增 ASIO 条目（Steinberg 版权、商标声明、使用的许可类型），这属于合规成本的一部分。

### 2.2 Rust 绑定现状

- `asio-sys`（Apache-2.0，`cpal` 官方仓库的一部分）提供 ASIO SDK 的原始 FFI 绑定：`build.rs` 用 `bindgen` 从头文件生成绑定，用 `cc` 编译 SDK 里的 C++ 宿主代码。要求：
  - Windows + MSVC 工具链；
  - LLVM/Clang（`bindgen` 依赖，`LIBCLANG_PATH`）；
  - ASIO SDK（`CPAL_ASIO_DIR`，或构建时自动下载）。
- `cpal` 0.18 已经有可选的 `asio` feature（`cpal = { version = "0.18", features = ["asio"] }`），底层就是 `asio-sys`。声屿当前已经依赖 `cpal 0.18`（共享输出与设备枚举），所以"能接进来"没有生态障碍。

### 2.3 是否必须动态加载 `asio*.dll`

必须动态加载，但不是链接某个固定 DLL：

- ASIO 宿主不链接厂商驱动。驱动由厂商安装时注册到注册表：64 位宿主读 `HKLM\SOFTWARE\ASIO`，32 位宿主读 `HKLM\SOFTWARE\Wow6432Node\ASIO`；每个驱动登记 CLSID 与 InprocServer32（DLL 路径）。
- 宿主 SDK 的运行时代码按名称枚举这些注册项，再加载对应 DLL 并取 `ASIOInit` 等入口；**32/64 位必须与宿主架构一致**，否则静默失败（设备列表里直接看不到）。
- 因此发布物体里不会有"asio.dll"依赖；真正被加载的是用户机器上的厂商驱动（或 ASIO4ALL）。这也解释了为什么"没装驱动"的表现是空列表，而不是加载错误。

## 3. 与现有 WASAPI 独占的关系

### 3.1 互斥性

同一块声卡上，ASIO 驱动与 WASAPI 独占**基本上互斥**：ASIO 驱动通常直接以内核流方式占用硬件；此时再开 WASAPI 独占会拿到 `AUDCLNT_E_DEVICE_IN_USE`，反过来也一样。共享模式能否同时出声取决于驱动的"释放/共享"策略（部分驱动允许，多个驱动不允许），不能作为设计前提。

所以两者不是"叠加"，而是**同一条输出通道的二选一**：

```
输出通道：WASAPI 共享（默认） / WASAPI 独占 / ASIO
```

切换策略应当是"先停引擎 → 关闭旧通道（含所有工作线程）→ 打开新通道 → 重建环形缓冲与管线"，与现在 `output_config_lock` 下的重建流程一致；不能热切换。

### 3.2 设备命名空间不通用

ASIO 设备名来自驱动注册表（如 `ASIO4ALL v2`、`Focusrite USB ASIO`），WASAPI 端点名来自 `IMMDevice`（如 `扬声器 (Realtek(R) Audio)`）。两者没有可靠的自动映射，**必须让用户显式选择 ASIO 驱动**，不能沿用"当前输出设备"的设置项去猜。

这意味着设置模型要新增一组字段（例如 `asio_driver: Option<String>`），并且不能复用 `output_device`——否则用户在 WASAPI 里选的端点会污染 ASIO 选择。

### 3.3 失败回退

沿用现有契约（这是硬约束，不是建议）：

- ASIO 打开失败 → 落到 **WASAPI 共享**，把具体原因写进输出状态与诊断页；
- **绝不把失败结果写回设置**（用户选的还是 ASIO，下次启动继续尝试）；
- 不自动重试（0.6.0 重写后的决定），由用户点"重新连接"。

比 WASAPI 更糟的一点：ASIO **没有** `IAudioSessionManager` 的等价物，无法在打开前枚举"其他进程是否正在用这个驱动"。占用冲突只能靠驱动返回 `ASE_*` 错误码事后发现，错误文案需要按驱动厂商补充（`ASE_DeviceInUse` 之外很多驱动返回自定义码）。

### 3.4 热插拔与设备变化

WASAPI 侧有 `IMMNotificationClient`（`device_notify.rs`）。ASIO 没有等价的系统级通知：驱动只能在 `asioMessage(kAsioResyncRequest)` 之类的消息里表达"我这边状态变了"，覆盖率因驱动而异。可行做法是"切歌/恢复播放时探测 + 用户手动重连"，代价是拔插 USB 声卡后可能出现一次失败重连。

## 4. 采样率 / 位深 / 声道

### 4.1 缓冲与采样率协商方式

ASIO 的协商是"查询 + 创建缓冲"两步，不是 WASAPI 的 `IsFormatSupported` 试探：

1. `ASIOGetChannels` / `ASIOGetBufferSize(min, max, preferred, granularity)` 拿驱动能力；
2. `ASIOGetSampleRate` / `canSampleRate(rate)` 判断采样率；部分驱动只允许 `ASIOSetSampleRate` 改率；
3. `ASIOcreateBuffers(bufferInfos, channels, bufferSize, callbacks)` 按选定采样率与缓冲帧数创建；
4. `ASIOStart` 后由驱动以 `bufferSwitch` 回调推动数据。

与现有逻辑的映射关系：

- 现有 `choose_session_rate` 的"源采样率优先、否则最近回退"可以原样复用，只是"设备是否支持"换成 `canSampleRate`。
- Bit-Perfect 判定仍可用"实际协商采样率 == 源采样率"，语义不变。
- 缓冲帧数：现有独占侧按设备默认周期开流；ASIO 需要显式给 `bufferSize`（受 min/max/granularity 约束）。播放器不需要极小缓冲，取 `preferred` 或"接近 10–20 ms"即可，**不要为了低延迟牺牲稳定性**。

### 4.2 与 0.6.x 多采样率协商的兼容性

逻辑兼容，代价在"换率成本"：

- 现在切歌换采样率时，独占会话重建一次（百毫秒级），管线里的重采样只发生一次。
- ASIO 换率要 `ASIOStop → ASIOdisposeBuffers → ASIOcreateBuffers`，部分驱动还要求用户在其控制面板里先改率（否则 `createBuffers` 拒绝或内部重采样）。实测成本可能到数百毫秒，且切换瞬间容易有一声爆音。
- 结论：可以沿用"整会话跟随采样率"的设计，但需要给 ASIO 增加"换率失败就锁在当前率 + 管线重采样"的降级，而不是反复重开。

### 4.3 位深

ASIO 的采样类型是一组枚举（`ASIOSTInt16LSB`、`ASIOSTInt24LSB`、`ASIOSTInt32LSB`、`ASIOSTFloat32LSB` 等，含 MSB 变体）。声屿内部是 f32：

- `Float32LSB`：直接送，最省事；
- `Int32LSB` / `Int24LSB`：需要移位与限幅；
- 真 Bit-Perfect 要求"源位深 → 设备同容器直出"，与现在 WASAPI 侧选 `PcmFormat` 的思路一致，但 ASIO 没有 `WAVEFORMATEXTENSIBLE` 的 valid bits 概念，只能按驱动声明的能力选。

### 4.4 声道

- ASIO 的声道数由驱动报告，**没有** `SpeakerLayout` / `KSAUDIO_SPEAKER_*` 语义。现有"ITU-R BS.775 下混、按设备布局直达"的映射表不能直接套用。
- 若做最小范围：只支持立体声（前 2 声道），多声道明确标注"暂不支持"。若要支持多声道，需要额外的"ASIO 声道映射"设置（按驱动 channel name 或用户手工指派），这是独立于当前 `channel_mapping` 的一摊工作。
- 现有独占的"设备不接受环绕格式就退回立体声并提示"逻辑可以复用为 ASIO 的降级路径。

### 4.5 DSD

**仍然走 PCM。** 现在 `dsd.rs` 把 DSD 解码成 PCM（DSD64→44.1k 等），输出侧无从区分。ASIO 的原生 DSD（厂商扩展）与 DoP 都不在这次范围内；如果将来要做，属于"解码器 + 输出格式"两条链同时改，不是开一个 ASIO 通道就能顺带解决的。

## 5. 用户门槛

| 场景 | 表现 | 处理 |
| --- | --- | --- |
| 没装任何 ASIO 驱动 | 注册表无项，驱动列表为空 | 设置里显示"未检测到 ASIO 驱动"，给出"安装 ASIO4ALL 或声卡厂商驱动"的说明；不报错弹窗 |
| 只有板载声卡 | 通常无 ASIO 驱动 | 同上；板载 + ASIO4ALL 可用，但音质/稳定性不如直接 WASAPI 独占 |
| 蓝牙耳机 | 没有 ASIO 驱动 | 不能选 ASIO；蓝牙本来只支持固定采样率，继续用共享 |
| 专业 USB 接口 | 厂商驱动已注册，可枚举 | 选中即用；设备被其他软件占用时返回驱动错误，需要文案解释 |
| 32 位驱动 + 64 位应用 | 列表里看不到（静默失败） | 只能提示"驱动需 64 位"；这是驱动安装问题，应用无法修复 |

- **ASIO4ALL 是第三方免费但闭源的工具**，不能随声屿分发，也不能默认引导用户"必须装"。它本质上是 WDM 之上的一层包装，装了它之后 WASAPI 独占与 ASIO4ALL 往往互相打架，需要在使用说明里写清楚"二选一"。
- 驱动安装需要管理员权限；部分未签名驱动会被 Windows 拦截。这些都不是应用侧能绕过的。

## 6. 替代评估：ASIO 到底多给什么

| 需求 | WASAPI 独占 + Bit-Perfect | ASIO | ASIO 增量 |
| --- | --- | --- | --- |
| 绕开 Windows 混音 | 是（独占流） | 是 | 无 |
| 按源采样率直出 | 是（`choose_session_rate`） | 是 | 无 |
| Bit-Perfect 标记 | 是 | 可等价实现 | 无 |
| 多声道 | 是（按设备布局，含下混） | 是，但布局语义要自己补 | 少 |
| 延迟 | 独占约 10–20 ms 量级 | 可到 2–5 ms | **播放场景无感** |
| 专业接口驱动稳定性 | 取决厂商 WASAPI 实现 | 通常更好 | 有 |
| 硬件 DSD 直出 | 否（DSD 已解成 PCM） | 需厂商扩展，本次不做 | 无 |
| 其他进程占用检测 | 有 `IAudioSessionManager` | 无 | **WASAPI 更好** |
| 设备热插拔通知 | 有 `IMMNotificationClient` | 基本没有 | **WASAPI 更好** |
| 装好即用 | 是 | 需装驱动/ASIO4ALL | **WASAPI 更好** |

结论：对"听歌"这个场景，ASIO 的真实增益集中在**专业声卡用户的兼容性与延迟余量**，而不是音质。声屿现有链路的音质上限已经由"独占 + 源采样率 + 不做 DSP"决定，换 ASIO 不会让同一首歌更好听。

## 7. 若做：最小可行范围与风险清单

### 7.1 最小可行范围

1. 设置 → 音频新增"输出通道"三选一：WASAPI 共享 / WASAPI 独占 / ASIO；ASIO 另选驱动名（独立字段，不复用 `output_device`）。
2. 只做立体声、`Float32LSB`（次选 `Int32LSB`）；采样率沿用现有"源优先、失败回退"逻辑；缓冲取驱动 `preferred`。
3. 失败回退严格沿用现有契约：落共享、不写回设置、不自动重试、原因进诊断页。
4. 不做：DSD 原生/DoP、多声道布局、驱动控制面板内嵌、ASIO4ALL 捆绑、自动下载 SDK。
5. 诊断页补三行：驱动名、协商采样率/缓冲帧数、`ASIOGetSamplePosition` 与时间戳的偏差（用于判断驱动是否在内部重采样）。
6. 发布侧：`THIRD-PARTY-NOTICES.md` 增加 Steinberg ASIO 条目；构建脚本显式要求 `CPAL_ASIO_DIR`（禁止构建期自动下载）；更新包里不放 SDK。

### 7.2 风险清单

| 风险 | 等级 | 说明 | 缓解 |
| --- | --- | --- | --- |
| 许可合规 | 高 | GPLv3 版不能与 MIT 混；专有许可需显式接受且不可分发 SDK | 只用专有许可 + 构建机本地 SDK + 法务确认；不把 SDK 入仓 |
| 构建链 | 中高 | 需要 LLVM/Clang + MSVC + SDK，CI 与本地构建都要多一套前置 | 单独构建开关；没有 SDK 时跳过 ASIO 后端，不影响现有构建 |
| 与 WASAPI 互斥 | 中 | 二选一，切换要重建会话；用户可能两边都开导致失败 | 设置层做互斥单选；失败文案指向"另一个通道正在占用" |
| 无法检测占用 | 中 | 只能事后拿到驱动错误码 | 诊断页展示原始错误码；提供"重新连接" |
| 热插拔 | 中 | 无系统通知，拔插后可能要手动重连 | 播放前探测 + 手动重连入口 |
| 多声道语义 | 中 | ASIO 无布局概念，现有下混逻辑不能用 | 最小范围只做立体声 |
| 驱动质量 | 低–中 | 劣质驱动可能爆音、卡死甚至蓝屏（内核态） | 免责声明 + 只做官方驱动；不替代系统默认通道 |
| 支持成本 | 高 | 驱动组合无穷，问题定位依赖厂商面板 | 只承诺"能枚举、能开流、能回退"；不做驱动排障 |
| 商标 | 低 | "ASIO" 不能进产品名 | 只在关于页/文档写"支持 ASIO 输出" |

## 8. 最终建议

- **不做**（0.6.x 周期）：现有 WASAPI 独占 + Bit-Perfect 已覆盖播放器场景的音质诉求；ASIO 的代价集中在许可与支持成本，收益集中在少数专业声卡用户，投入产出不成立。
- **条件做**：如果后续出现"某型号专业接口在 WASAPI 独占下稳定不可用"的成规模反馈，按 7.1 的最小范围做，并且先解决许可路径与构建链两个前置条件，再动 `audio/` 代码。
- **不要做**的形态：为了"参数好看"把 ASIO 做成默认通道；把 ASIO4ALL 打包进安装包；用 GPLv3 版 SDK 而不改项目许可；承诺原生 DSD。

## 参考

- Steinberg 开发者门户 · ASIO 开源许可说明（GPLv3 版本、商标规则、FAQ）：<https://www.steinberg.net/developers/asiosdk-open/>
- Steinberg 开发者门户首页（ASIO 仍提供专有许可）：<https://www.steinberg.net/developers/>
- `asio-sys`（Apache-2.0，构建要求与 SDK 定位）：<https://crates.io/crates/asio-sys>
- `cpal` feature 列表（`asio` feature 需要 ASIO 驱动与 LLVM/Clang）：<https://lib.rs/crates/cpal/features>
- `cpal` 仓库 README · ASIO on Windows（`CPAL_ASIO_DIR`、VC 环境、ASIO4ALL 说明）：<https://github.com/RustAudio/cpal>
- ASIO 驱动注册表位置（64 位 `HKLM\SOFTWARE\ASIO` / 32 位 `Wow6432Node`）：<https://www.pnpon.com/article/detail-270.html>
