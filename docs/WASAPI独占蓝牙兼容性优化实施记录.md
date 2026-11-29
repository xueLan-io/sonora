# WASAPI 独占蓝牙兼容性优化实施记录

日期：2026-10-27。目标：蓝牙设备上独占模式不再"设置未保存"式失败，格式协商兼容只接受固定采样率/特定结构蓝牙驱动，失败自动回退共享并留下可读诊断。

## 改动清单

### 1. 格式协商（`src-tauri/src/audio/wasapi_exclusive.rs`）
- 新增 `plan()` 候选序列：采样率按 48 → 44.1 → 96 → 88.2 → 192 → 176.4 kHz 逐级回退；同一位深布局先 `WAVEFORMATEXTENSIBLE` 再 `WAVEFORMATEX`（蓝牙驱动对两种结构接受度不一）。诊断探针（pinned）仍固定 48 kHz 单格式。
- `wave()` 参数化采样率；协商成功返回 `(client, format, rate)`，`Initialize` 对齐重算与事件周期均按实际 rate。
- 非 48 kHz 采样率由 `RateAdapter`（有状态线性重采样，48 kHz 引擎管线 → 设备率）转换后再打包，避免变速；历史帧收敛 ≤ 2，跨事件无接缝（单元测试覆盖 44.1/88.2/96/192 kHz 斜坡与恒定信号）。

### 2. 蓝牙检测与自动回退共享（`output.rs` / `device_session.rs` / `audio/mod.rs`）
- `device_transport()`：读 `PKEY_Device_EnumeratorName == BTHENUM`，缺失时按友好名关键词（Bluetooth / 蓝牙）回退；结果写入会话诊断 `device_transport`。
- `DeviceSession` 新增 `bluetooth` 标记（流打开失败也会标记）。
- 独占失败且设备为蓝牙时：自动以共享模式重开（启动、运行时切换、周期重连三条路径一致），落地后把 `wasapi_exclusive=false` 持久化并广播 `settings-updated`，提示固定为
  "蓝牙设备通常仅支持固定采样率，独占模式可能失败。已自动切换至共享模式，音频播放不受影响。"
- 共享也失败时保留位置暂停，错误信息含具体原因；非蓝牙设备维持原回滚行为。
- `change_output` 返回实际生效配置（`OutputSwitch{landed,rollback}`）；`commit_patch` 持久化 landed 而不是请求值，UI 勾选与运行状态一致。

### 3. 诊断与提示
- 失败原因分类 `failure_reason()`：`AUDCLNT_E_DEVICE_IN_USE / DEVICE_INVALIDATED / EXCLUSIVE_MODE_NOT_ALLOWED / SERVICE_NOT_RUNNING` 及其余按 HRESULT 归类，写入 `exclusive_failure_reason`；`format_attempts` 每项附采样率与 support hresult；回退记录 `exclusive_fallback{transport,reason,notice,failed_session}`。
- 设置页诊断弹窗新增"兼容性诊断"区块（传输类型 / 采样率 / 失败原因 / 回退记录 / 格式尝试）。
- 设备状态栏对蓝牙设备追加"建议使用共享模式以获得最佳兼容性"；独占开关说明文字更新（多采样率协商 + 蓝牙建议 + 自动回退）。
- 前端提示细化：音频类设置失败前缀改"输出设置未生效"；蓝牙回退成功以 info toast 展示固定提示，不再出现笼统"设置未保存"错误。

## 验证
- `cargo test`：249 通过 / 0 失败（新增 plan 顺序、RateAdapter 接缝与漂移、失败原因分类、蓝牙回退持久化与死设备报错等 6 项）。
- `npm run check:js`：69 个前端文件语法与导入通过；`npm test`：72 通过。
- 真机蓝牙独占行为需在启用 BTHENUM 端点的设备上人工验收：开启独占 → 失败时观察 info 提示与设备状态栏，诊断弹窗读取格式尝试与失败原因。

## 附：音乐库批量勾选去索引化（2026-10-27 同轮）

现象：批量勾选时先勾的项有概率在重绘后掉选。根因是选择链路上的数组下标状态——shift 范围锚点 `anchor` 存的是下标、行缓存 `rowCache` 按下标键控、`render()` 会把勾选裁剪到当前可见列表，异步重绘（切歌/扫描完成/收藏变化）一旦重排列表就丢勾选。

- 新增 `app/js/list-selection.js`：`createSelection()` 以唯一 ID（曲目 id）管理勾选 Set + ID 锚点 + id→位置映射；`bind(listed, known)` 只清理真正从音乐库消失的 ID，离开视图/排序的勾选保留；`rangeTo(id, keep)` 按锚点 ID 展开范围，锚点失效时按修饰键退化（keep→toggle，否则 solo），绝不引用过期位置。
- `library-browser.js`：`select()` 改为按曲目 ID 触发（行点击/复选框/键盘一致）；`rowCache` 改按 ID 键控（重排复用同一行元素，勾选框不错位）；`updateSelection()` 按"视图内覆盖数"呈现全选态（勾选可包含视图外曲目）。
- 测试：新增 `scripts/test-list-selection.mjs` 7 项（重排/重绘不掉选、库内保留与消失清理、ID 锚点范围、追加语义、锚点失效退化、单选替换、Set 语义）；`npm test` 79 全绿。

## 附：桌面歌词 IPC 节流与刷新率设置（2026-10-27 同轮）

现象：播放时开启桌面歌词导致游戏卡顿——歌词窗口以 60fps rAF 逐帧写 CSS 变量与滚动，且同时接收全速率 `player-state` 广播并每 250ms 主动轮询 `get_player_state`、每 1s 轮询设置。

- Rust 节流（`audio/state_delivery.rs`）：新增 `DesktopRateGate`——播放/暂停切换、切歌、seek（位置跳变 >1.5s）即时穿透，稳态按间隔放行（默认 250ms，`low_refresh` 时 1s）；引擎发布闭包改为"全量 `player-state` 广播（主窗/托盘/系统媒体不受影响）+ 节流后 `desktop-lyrics-state` 定向 `emit_to("desktop-lyrics")`"。歌词窗口不再订阅全量广播（已核实 Tauri 2.12.3：Rust 侧 `app.listen` 的 Any 目标监听器仍能收到广播，歌词窗口退订后不再被全量状态轰炸）。
- 设置（`state.rs` DesktopLyricsSettings）：新增 `low_refresh`（降低桌面歌词刷新率，serde 默认 false）与 `word_gradient`（逐字渐变，serde 默认 true，兼容旧存档）；`set_desktop_lyrics` 与 `commit_patch` 保存后同步引擎节流间隔，启动时按存档初始化。
- 前端（`desktop-lyrics.js`）：只订阅 `desktop-lyrics-state`；`get_player_state` 轮询降级为看门狗（推送中断 >2.5s 才发起，间隔 1s/隐藏 2s）；设置轮询 1s→2s（主通道为 `settings-updated` 事件）。`low_refresh` 时用 120ms 定时器替代逐帧 rAF（约 8fps）；`word_gradient` 关闭时按整行渲染（无逐字 span、无逐帧样式写入、无 rAF 循环）。
- 设置页（`settings-layout.js`）：桌面歌词卡片新增"降低桌面歌词刷新率""逐字渐变"两行开关，走 `configureDesktop` 持久化并实时生效。
- 测试：新增 `DesktopRateGate` 单元测试 2 项（穿透/节流/seek/切歌/暂停、慢速间隔与钳制）；`cargo test` 251 全绿，`npm test` 79 全绿。

## 附：独占避让——其他应用正在播放时自动释放独占（2026-10-27 同轮）

现象：开启独占后，游戏等未适配独占的应用直接静音。机制：用 `IAudioSessionManager2 → GetSessionEnumerator` 枚举当前输出设备上的音频会话，`IAudioSessionControl2::GetProcessId` 排除自身进程，发现其他进程的**活跃**（`AudioSessionStateActive`）渲染会话时自动把独占切回共享并提示。

- 探测（`wasapi_exclusive.rs`）：`other_active_sessions(endpoint)` —— COM MTA 下枚举，枚举失败按"可独占"处理不阻塞正常路径；纯分类 `classify_sessions(sessions, self_pid)`（排除自身/非活跃/去重）可独立单测。
- 静音会话不再阻止独占（2026-10-27 补）：仅凭 `AudioSessionStateActive` 会把壁纸引擎、常驻播放器这类"挂着会话但输出全零"的进程也算成正在播放，导致独占被无谓拒绝。现在对每个会话 `QueryInterface(IAudioMeterInformation)` 采样峰值（4 次 × 15ms 取最大，阈值 `1e-4`），只有真的在出声的进程才触发避让；被忽略的 PID 记入诊断 `silent_sessions_ignored`。取不到峰值的会话按"在播放"处理（保守）。BLE 耳机实测：Wallpaper Engine 静音会话下独占正常打开。
- 切换时守卫：`exclusive::run()` 在格式协商**前**探测，发现外部出声流即返回带 `EXCLUSIVE_YIELD_MARKER`（"其他应用正在播放"）的错误；工作线程对该错误不再叠加通用排障话术。设备会话以 `other_streams` 标记该原因。
- 引擎回退：`fallback_exclusive_to_shared` 按 `other_streams`/蓝牙标记选择提示（`OTHER_STREAMS_FALLBACK`："检测到其他应用正在播放，已自动切换至共享模式，避免其被独占静音；关闭该应用后可重新开启独占。"），共享也不可用时**恢复原会话**（避让路径下独占仍可用），统一持久化 `wasapi_exclusive=false` 并记录 `exclusive_fallback{transport:"other-streams"}`。启动、切换、周期巡检三条路径一致。
- 周期巡检：引擎 2s 设备检查里，独占连接且**未播放**时探测当前端点（`yield_exclusive_for_other_streams`），发现外部出声会话即让出共享（保留播放位置）；正在播放时不探测——独占持有期间其他应用的共享激活本来就会失败，无从检测。
- 已知边界：应用已在独占持有期间反复尝试激活的场景（会话不呈活跃态）无法靠会话枚举发现；系统提示音恰好在切换瞬间播放会触发一次避让（语义正确）；静音判定窗口内（约 45ms）突然开始发声的外部应用仍会被静音接管。
- 测试：`classify_sessions` 峰值分类（含同进程多会话/低阈值/自身排除）、真机端点会话枚举冒烟（断言不含自身 PID）、切换避让落共享并持久化、暂停独占周期让出共 4 项；`cargo test` 301 全绿，`npm test` 79 全绿。

## 附：切歌/暂停恢复毫秒级淡入淡出（2026-10-27 同轮）

现象：切歌、暂停/恢复、seek 在块边界把波形从任意幅度硬切到静音（或反向），产生爆音。机制：输出回调内建 10ms 增益斜坡闸 `FadeGate`（整数帧位计算增益，恰好到达 1.0 后直通、稳态零开销），独占与共享共用同一条 `build_renderer` 回调，一处实现两路生效。

- 淡出挂起协议：引擎在 `request_reset`（切歌/seek/停止）与 `Pause` 时置 `shared.pause_fade`；回调把淡出分支放在**最前**（先于 flush 与 is_playing 检查），因此残余数据总能先读到——按 EQ/音量链处理后逐帧降增益到零，再放行 flush。无需引擎-回调握手，标记由回调自行清除；快速恢复时 `Resume` 取消挂起，增益从中途平滑回升。
- 覆盖路径：切歌（旧曲目末块淡出 → flush 静音 → 新曲目首块淡入）、暂停（残余淡出后静音）、恢复/新会话/设备切换（首块从静音淡入）、seek 与停止（同一挂起机制）、AB 回跳（回跳块淡出）、欠载（补零块后重置增益，数据恢复时淡入）。
- 位置语义：淡出块读取的残余帧计入 `consumed_frames`，随后 `apply_reset` 按挂起重置目标覆盖，用户可见位置不受影响（偏移 ≤ 一个淡出时长 10ms）。
- 测试：`FadeGate` 斜坡数学（淡入到满、直通、淡出到零）、暂停淡出序列（末样本归零 + 标记清除 + 后续静音）、切歌三块序列（淡出/flush 静音+位置重置/新数据淡入）、欠载恢复淡入、引擎 Pause 挂起与 Resume 取消、`CallbackIo` 标志往返共 6 项新增；恢复播放首块断言同步更新为"从静音淡入"。`cargo test` 261 全绿，`npm test` 79 全绿。

## 附：播放期间阻止系统休眠/息屏（2026-10-27 同轮）

- 新增 `audio/keep_awake.rs`：`KeepAwakeGate` 状态闸（纯逻辑，仅在变化时调用平台钩子，250ms 状态心跳不产生系统调用）+ Windows 平台调用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)`，暂停/退出恢复 `ES_CONTINUOUS`；调用失败记入 `LAST_ERROR` 供诊断。
- 引擎接线：`emit_state` 每次状态广播同步 `keep_awake_wanted()`（`playing || experience.owners 非空`——音频播放或 MV/试听占用期间保持唤醒）；引擎线程退出时显式恢复（线程终止本身也会使要求失效，双保险）。要求绑定在长生命周期的引擎线程上。
- 测试：状态闸仅在变化时触发平台调用（纯逻辑）、真机 API 往返（锁内读取，无并行竞态；断言调用未失败）、引擎判定（空闲/播放/MV 占用）共 3 项；`cargo test` 264 全绿，`npm test` 79 全绿。

## 附：设备热插拔兜底与自动恢复（2026-10-27 同轮）

基于引擎既有 2s 设备巡检循环（resolve_device / endpoint_present）扩展，无新增监听线程：

- **拔掉用户选定设备**：巡检发现当前端点消失且按名解析不到优先设备时，`arm_hotplug_fallback_if_needed` 记住原配置（设备名 + 独占标记，运行期有效、**不写设置**），把 `preferred_device` 切到系统默认、独占关闭，重连后自动续播并提示"已切换到系统默认输出（X）；重新连接后将自动恢复原设置"。
- **重新插入**：巡检在常规检查之前探测原设备（`try_hotplug_restore`，设备可用性注入便于测试）——恢复原设备名与独占设置、清除兜底、自动续播，提示"已恢复原输出设备：X"。恢复后独占若被其他流占用，走既有避让回退。
- **用户手动切换输出**（`change_output`）即清除兜底模式，以新配置为准；默认设备缺失（preferred 本就是 None）不挂起兜底，保持既有行为。
- 测试：拔掉挂起兜底 + 重复触发不覆盖 + 未插回不恢复 + 插回恢复原设备与独占、手动切换退出兜底模式共 2 项引擎测试；`cargo test` 266 全绿（0 警告），`npm test` 79 全绿。

## 附：SMTC 集成验收与补全（2026-10-27 同轮）

对 `system_controls.rs` 既有的 SystemMediaTransportControls 集成做验收审查，补齐三处缺口并建立可测性：

- **验收结论**：多媒体键（播放/暂停/上一首/下一首）、显示更新（标题/歌手/专辑/封面，封面经 WinRT 线程加载并带 revision 防串台）已有；缺口为 Stop 键、无曲目时的状态语义、时间线（浮层无进度条、不可拖动）。
- **补全**：`SetIsStopEnabled` + Stop 键 → 引擎 Stop；`playback_status(playing, has_track)`——无曲目报 `Stopped`（此前恒为 Paused）；时间线同步 `apply_timeline`（每条 player-state 回写 Position/StartTime/EndTime/MinSeekTime/MaxSeekTime，单位 100ns，位置钳制在时长内——浮层显示进度条并支持拖动）；`PlaybackPositionChangeRequested` → `seek_requested`（偏离当前播放位置 >1.5s 才下发 Seek，过滤自身回写时间线的回声）。
- **结构**：按钮映射 `button_action`、状态判定 `playback_status`、回声过滤 `seek_requested`、显示去重 `track_changed` 抽为纯函数；事件处理器改为具名构造函数（`on_button_pressed` / `on_position_change_requested`）。
- **安全加固**：封面路径来自标签——`SetThumbnail` 前校验文件存在且扩展名为图片（jpg/jpeg/png/webp/bmp），防止任意标签路径进入 WinRT 文件加载。
- **测试**：新增 4 项（五键映射含 Stop 与未支持按键、状态矩阵、seek 回声过滤与拖动接受、显示去重）；`cargo test` 270 全绿（0 警告），`npm test` 79 全绿。
- 已知边界：拖动目标与当前位置偏差 ≤1.5s 的请求被回声过滤器忽略（对 250ms 心跳的保守取舍）；SMTC 音量/倍速未接（引擎内部音量与系统流音量语义不同）。

## 附：CUE 分轨支持（2026-10-27 同轮）

整轨音频按 .cue 描述虚拟切分为多曲目——不拆文件，入库生成虚拟曲目记录，播放按 INDEX 偏移定位：

- **解析器（`library/cue.rs`）**：行式解析 REM/PERFORMER/TITLE/FILE/TRACK/INDEX（INDEX 01 为分轨起点、00 为前置间隙），多 FILE 段落归属正确，时间 `mm:ss:ff`（ff=1/75 秒）并容忍 `mm:ss`；编码 UTF-8 → GBK → 丢损回退；引号路径优先于空白分词；FILE 相对路径基于 CUE 所在目录解析，仅接受存在的音频文件；缺失 INDEX 01 的轨跳过。
- **虚拟曲目记录**：`expand_virtual_tracks` 展开为（音频路径、轨、时长）——非末轨时长=下一 INDEX 差值，末轨=文件时长-起点（文件时长经 `parse_file` 提供）。`virtual_track` 生成 Track：稳定 ID `cue-{fnv1a(音频指纹)}-{轨号}`（重复扫描幂等）、演出者/专辑按"轨级 → CUE 级 → 文件标签"层级回退、缺 TITLE 用"第 N 轨"、`cue_start_ms` 记录偏移。被 CUE 引用的音频文件在扫描主流程跳过整轨入库；封面沿用音频文件的标签封面缓存。
- **播放**：`TrackPipeline::open_at(path, rate, speed, offset)` 打开即定位到 INDEX 偏移，`seek_ms` 以虚拟曲目时间为准（内部换算 base+offset）；引擎 `load_track` 传入 `track.cue_start_ms`。虚拟时长即 `duration_ms`，切歌边界/进度/seek 全部按虚拟轨语义（淡入淡出等既有机制自动生效）。普通整轨走原 `open`（offset 0），诊断/交叉淡入等调用方不变。
- **边界**：cue 删除/改写后旧的虚拟曲目记录随既有"文件移除保留记录"语义处理；INDEX 00 前置间隙只记录不播放；多 FILE/混合 FILE 不支持的格式按单文件失败记录进扫描错误。
- **测试**：解析器 6 项（段落/INDEX/引号路径/时间格式/GBK 编码回退/展开时长与缺文件跳过/虚拟曲目层级与命名）+ 扫描器集成 1 项（wav+cue → 2 条虚拟分轨、整轨跳过、字段与时长断言、重复扫描幂等）+ 管线 1 项（偏移起播帧数、seek 虚拟时间映射）；`cargo test` 277 全绿（0 警告），`npm test` 79 全绿。

## 附：ReplayGain 响度均衡（2026-10-27 同轮）

- **标签读取（扫描时）**：`library/tags.rs` 经 lofty 专用 ItemKey 读取 `REPLAYGAIN_TRACK_GAIN/PEAK`（覆盖 ID3v2 TXXX、FLAC/OGG Vorbis 注释、APE）与 Opus `R128_TRACK_GAIN`（Q7.8 定点 ÷256 转 dB）；`parse_gain_db` 校验 ±60 dB、`parse_peak` 校验 0..2，非法数据不均衡。`ParsedTrack`/`Track` 新增 `replay_gain_db/peak`（serde 默认，旧库兼容）；CUE 虚拟曲目继承整轨音频的标签。
- **输出增益链**：引擎 `load_track` 把标签增益换算为线性系数写入 `Shared.replay_gain`；已知峰值时收紧上限防削波（`min(gain_db, -20·log10(peak))`），系数钳制 [0,4]；`RingIo::output_gain` 在音量/睡眠淡出之后乘上该系数——与音量平滑、淡入淡出闸正交。开关关闭时系数强制 1.0。
- **设置**：`Settings.replay_gain`（默认开）+ 设置页"播放偏好"新增"响度均衡（ReplayGain）"行；`commit_patch` 与引擎启动时同步 `Shared.replay_gain_enabled`，开关实时生效。
- **测试**：FLAC 端到端（REPLAYGAIN_TRACK_GAIN/PEAK、R128、无标签）+ 解析器范围校验 + 增益链回调（缩放输出/开关直通）+ 引擎换算（-6dB 直算、+9dB 被峰值上限收紧到 +6.02dB、关闭恢复 1.0）共 5 项；`cargo test` 281 全绿（0 警告），`npm test` 79 全绿。
- 已知边界：只读轨道级增益（REPLAYGAIN_ALBUM_GAIN/R128_ALBUM_GAIN 未用——专辑模式需要队列上下文）；不写标签；增益突变发生在切歌边界（淡入淡出覆盖）。

## 附：频谱分析与假无损检测（2026-10-27 同轮）

- **分析器（`audio/lossless.rs`）**：抽样解码——时长 >20 秒取 10%/45%/80% 三个不超过 6 秒的窗口（短片取起点单窗口，总帧数上限 200 万）→ 16384 点 Hann 窗、50% 重叠平均功率谱；以 1–4 kHz 中位电平为 0 dB 参考，按“高于参考 55 dB”从奈奎斯特向下扫描有效截止，统计截止后 1.05–1.25 倍频段落差（断崖）与 1/6 倍频程分布。
- **解码**：优先 `media_compat::AudioReader`（随包 FFmpeg，覆盖 WAV/FLAC/APE/WV/TTA/Opus 等），组件缺失或解码失败回退 `SourceDecoder`；全程只读，不改变播放、DSP 或源文件。新增 `analyze_audio_lossless` 命令供前端按曲目调用。
- **判定**：仅对无损/未知容器给结论——截止 ≥95% 奈奎斯特判“符合无损特征”；截止 <95% 且断崖 ≥35 dB 判“疑似有损转码”（按截止比例与断崖计算置信度）；其余“无法确定”；mp3/aac/ogg 等有损容器标“有损/未知源”，只展示频谱。报告含容器、解码器、窗口/帧数、截止、断崖、置信度、频段与中文结论。
- **展示**：音乐库/歌单右键新增「频谱 / 假无损检测…」，模态框显示结论徽标、截止/奈奎斯特、断崖、置信度、抽样窗口与频谱柱状图，并附“不能替代盲听/编码器取证”说明；原「导出音频诊断…」的 `report.json` 增加 `spectrum` 区块并另写 `spectrum-analysis.json`（源解码前 10 秒窗口）。
- **测试**：6 项——全带噪声判无损、16 kHz 低通噪声判有损转码、有损容器不判定、短输入/静音拒绝、FFmpeg 端到端（全带/低通 WAV→FLAC 后分析并序列化）；`cargo test` 287 全绿（266 lib + 21 集成，0 失败），`npm test` 79 全绿，`check:js` 71 文件通过。
- **已知边界**：结论基于抽样窗口的平均频谱，不能识别升频后再编码、EQ 重制或无损重编码；44.1 kHz 升频到 48 kHz 的文件可能因截止在 22.05 kHz（奈奎斯特的 91.9%）被判“疑似”；极短或近乎静音的曲目会拒绝分析。

## 附：Bit-Perfect 动态采样率与独占/共享热切换（2026-10-27 同轮）

目标：独占模式不再把所有曲目强行重采样到 48 kHz，而是让整个输出会话跟随源采样率；同时把独占/共享切换从“设置页保存后重连”升级为运行期真实热切换。

### 1. 会话采样率在开流前确定（`device_session.rs` / `output.rs` / `wasapi_exclusive.rs`）

- `choose_session_rate(exclusive, desired, supports)`：独占且设备通过 `IAudioClient::IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, …)` 接受目标采样率时，会话采样率 = 源采样率（44.1/48/88.2/96/176.4/192 kHz 等）；源采样率不被接受时，回退到设备真正支持的最近采样率（48 → 44.1 → 96 → 88.2 → 192 → 176.4 kHz），使重采样只发生在管线里一次，而不是“先凑 48 kHz 再在独占线程内二次线性转换”。共享模式固定 48 kHz，由 Windows 混音器处理。探测在引擎线程已进入 COM MTA 后进行。
- 会话采样率决定整条链路，而不是只改设备端：环形缓冲尺寸、`RingIo.rate`/`out_rate()`、`build_renderer` 里的 EQ 与 `FadeGate`、静音虚拟消费线程、频谱线程、`TrackPipeline` 的重采样目标、`ms_to_frames`/`frames_to_ms` 时间映射全部使用该值。
- `wasapi_exclusive::plan(pinned, device_format, preferred_rate)` 把首选采样率排在最前，随后仍保留 48 kHz 起的完整回退序列（44.1/48/96/88.2/192/176.4）与同一位深“先 EXTENSIBLE 后 WAVEFORMATEX”的顺序；`rate_supported()` 复用同一套候选格式做预探测。`OutputHandle.sample_rate` 返回真实协商结果。
- `RateAdapter` 退化为安全网：仅当设备最终协商出的采样率与会话采样率不一致时才存在，且按 `options.source_rate` 参数化，不再写死 48 kHz。真正 Bit-Perfect 时会话率 == 设备率，适配器不创建，PCM 直接写入设备。
- DSD 标签采样率是 1-bit 原始速率（2.8224/5.6448/11.2896 MHz），解码器按 64 抽取为 PCM，因此 `normalize_source_rate()` 先 `/64` 映射到 44.1/88.2/176.4 kHz；非法或越界标签（0、<8 kHz、>768 kHz）回退 48 kHz。
- Bit-Perfect 的对外结论以**实际协商结果**为准：`DeviceSession.bit_perfect = 独占 && 流已打开 && 协商采样率 == 会话采样率`，`PlayerState` 新增 `output_rate` 与 `bit_perfect`（serde 默认，旧前端/旧存档兼容）。

### 2. 运行期独占/共享热切换

- 新增 `EngineCommand::SwitchOutputMode { exclusive, rollback_on_failure, cancelled, reply }` 与 `AudioEngine::switch_output_mode()`：保留当前设备与曲目位置，按新模式重开会话，成功后确认、失败自动回滚到切换前配置并续播；超时会取消请求并保持原输出。
- 新增 Tauri 命令 `switch_output_mode`（`commands/settings.rs`，已在 `lib.rs` 注册）：成功后把**实际落地**的模式与设备写回设置并广播 `settings-updated`；持久化失败同样触发回滚，保证 UI 勾选与运行状态一致。
- 设置页输出诊断弹窗新增“立即切换为独占/共享输出”按钮与「当前采样率」「Bit-Perfect」两项指标；`api.switchOutputMode(exclusive)` 对接前端。切换不改变当前曲目、播放位置与播放/暂停状态。
- 既有回退语义保持不变：蓝牙或“其他应用正在播放”导致独占不可用时回退共享并持久化；共享也不可用时恢复原会话/暂停并保留位置。

### 3. 边界

- 交叉淡入中的 `incoming` 管线沿用当前会话采样率，不在淡入过程中切换输出，避免半途重建设备；切歌完成后才按新曲目源采样率重新协商。
- 会话采样率变化会重建当前曲目管线并按原位置续播；重建失败则暂停并给出可读提示，不把输出留在半可用状态。
- 同一采样率请求只协商一次（`DeviceSession.requested_rate` 记录），设备回退后连续播放同采样率曲目不会反复断开/重开输出。

### 4. 验证

- 新增测试：`choose_session_rate` 4 项（跟随源/回退到受支持采样率/共享固定/越界）、模拟会话采样率、源采样率归一化（含 DSD 与非法标签）、独占跟随 44.1 kHz 并报 Bit-Perfect、共享恒 48 kHz、设备拒绝 192 kHz 时回退到 44.1 kHz 且不变调、同一请求不重复重开、Bit-Perfect 需同时满足设备率=会话率=源采样率、运行期热切换往返（位置/设备/采样率保持）、热切换失败回滚、首选采样率协商顺序，共 13 项。
- `cargo test`：301 通过 / 0 失败（280 lib + 21 集成，4 ignored）；`cargo check` 无警告；`npm test` 79 通过；`npm run check:js` 71 个文件通过。
- 真机验收仍建议覆盖：DAC 在 44.1/96/192 kHz 独占下的实际设备率、蓝牙 A2DP 固定率的回退提示、独占 ↔ 共享热切换时无爆音/位置连续。
- 实测样例（2026-10-27，本机）：默认端点「耳机 (realme Buds T310)」独占仅接受 44.1 kHz；「扬声器 (Realtek High Definition Audio)」接受 44.1/48/96/192 kHz。旧版固定 48 kHz 因此在耳机上必然失败，当前版本会自动落到 44.1 kHz。
- 真机开流验证（2026-10-27）：Realtek 端点以 44.1/48/96 kHz 三种首选采样率独占打开成功，`OutputHandle.sample_rate` 与请求一致；耳机端点（realme Buds T310）在 Sonora 未占用设备、壁纸引擎仅有静音会话时以 **44.1 kHz** 独占打开成功（`initialize: ok`，`silent_sessions_ignored` 记录了被忽略的静音 PID）。
