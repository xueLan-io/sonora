# 迁移至 Slint 实施记录（阶段一）

> 分支 `slint-migration`，起点 `master@6318560`（v0.7.0 发版后）。
> 目标：把「Tauri + WebView 前端」整体换成「Slint 原生自绘 UI」，行为与观感保持一致。

## 1. 结论

阶段一打通了迁移的关键路径，不是探针，是**能跑真实曲库、能播、能看歌词的 Slint 应用**：

- 业务内核已经与 Tauri 彻底解耦，抽成独立 crate `sonora-core`（约 4.2 万行），Tauri 版与 Slint 版**共用同一份内核**。
- Tauri 版功能不受影响（同一次改动里两套壳都编译通过、测试通过）。
- Slint 版已实现：
  - 外壳：自绘标题栏（无边框 + 拖动 + 最小化/最大化/关闭）、系统托盘（左键唤出、右键菜单：显示/播放暂停/下一首/退出）、关闭到托盘、侧栏（真实歌单）、深浅主题实时切换。
  - 曲库：歌曲/专辑/歌手三视图（下划线页签 + 右侧计数）、曲目行带封面与无损/Hi-Res 徽章、工具条「播放全部」胶囊 + 右侧搜索/排序字段/正倒序图标组、搜索（点图标展开输入）、导入文件夹与添加文件（后台扫描 + 进度 + 完成后自动重载）、歌单详情、专辑/歌手详情。
  - 播放：播放条（播放/暂停/上下曲/进度/音量/封面/收藏/模式循环）、播放队列抽屉（跳转/移除/清空待播）、听歌页（封面 + 同步歌词高亮 + 自动滚动 + 翻译行 + 点句跳转 + 上下渐隐 + 全局按键）。
  - 统计视图：收听排行（播放次数）、我喜欢（真实收藏，可增删）、最近播放。
  - 设置：与 Tauri 版同构的双栏版面——进入设置后整条侧栏换成设置自己的导航（返回音乐 / 设置标题 / 九个分类 / 分隔 / 均衡器与播放 + 投送与共享），右侧是 32/44 内边距的滚动内容，分类页内容列固定 920，均衡器与投送两页整宽。九页卡片（外观 / 播放 / 歌词 / 插件管理 / 音乐库 / 后台与快捷键 / 更新与集成 / 格式与帮助 / 系统与关于）+ 均衡器十段 + 投送共享全部按参考图还原，详见 §8。
  - 桌面歌词：独立 `Window`（`no-frame` + `always-on-top` + `WindowMoveArea` 拖动），
    显示当前句与译文，播放条与设置页都能开关。
- 尚未迁移：MV 页与视频小窗（libmpv 原生播放）、均衡器十段与设备曲线、动态壁纸与 scene、逐字歌词、标签工具与解密、DLNA 投送、更新与资料包、单实例与文件关联。这些在 Tauri 版仍在 `src-tauri` 里，按 §6 的顺序继续。

## 2. 三层架构

```
crates/sonora-core   业务内核（无 UI 依赖）：音频引擎 / 曲库 / 歌词 / 标签 / 投送 / 视频解码
   ├── src-tauri     Tauri 壳：命令层、窗口、托盘、WebView、更新、资料包
   └── slint-app     Slint 壳：原生窗口、.slint 页面、回调 → 引擎命令
```

关键约定：

- **内核绝不依赖任何 UI 框架**。需要向界面广播状态时只认 `sonora_core::events::Sink`
  （`Sink::emit` / `Sink::emit_to`，可空实现），Tauri 壳在 `lib.rs` 里用 `AppHandle`
  拼出适配器，Slint 壳直接 `Sink::null()` 后轮询引擎状态快照。
- **`crate::` 路径保持原样**。`src-tauri/src/lib.rs` 用 `pub use sonora_core::{audio, db, ...}`
  重新导出模块，命令层 0 改动；`model/audio/db` 等模块内部路径也不用改。
- 只有三处跨层引用被真正搬走：`is_video`（→ `core::video`）、歌词写入锁 `WRITE_LOCK`
  （→ `core::lyrics`）、`media_compat` 测试里的 `local_update::no_links`（改为本地清理）。

## 3. 设计令牌一致性

`slint-app/ui/theme.slint` 的 `Theme` 全局逐项照抄 `app/styles.css`：

| 令牌 | 深色 | 浅色 |
| --- | --- | --- |
| bg / bg-elevated | #141414 / #1e1e1e | #eef1f6 / #ffffff |
| bg-hover / bg-active | #2d2d2d / #333333 | #e5eaf2 / #dbe2ee |
| text / text-secondary | #e0e0e0 / #a1a1a1 | #1d2430 / #5b6575 |
| primary / on-primary | #d5d5d5 / #252525 | #343d4d / #f4f6fa |
| 布局 | player-h 92 / titlebar-h 36 / sidebar-w 200 | 同左 |
| 圆角 | 4 / 6 / 10 / 14 | 同左 |

页面内**不允许**写死颜色，一律 `Theme.xxx`；新增令牌先改 `theme.slint` 再改页面。

行高、列宽、边距也按 CSS 取值：表头 40px、曲目行 64px、字号 13px、侧栏导航 42px、
播放条 padding 8/22、`#player-bar` 92px。

## 4. 踩坑记录（全部踩过，后续沿用）

### 4.1 内核抽取（Rust 侧）

1. `crate::` 路径靠 `pub use sonora_core::{audio, db, …}` 续命，命令层 0 改动；但原来
   `pub(crate) mod source / storage` 的项，跨 crate 后命令层报 `E0603: module is private`，
   要改成 `pub`。
2. **测试夹具必须随 crate 走**：`env!("CARGO_MANIFEST_DIR")/tests/fixtures/tag-tools`
   指向 core 目录，得复制一份到 `crates/sonora-core/tests/fixtures`，否则 tag-tools、
   metadata_jobs 一批测试全挂。
3. `AudioEngine::start(app: AppHandle)` 换成 `Sink` 后，真正用 `app` 的只有 `engine/mod.rs`；
   各子模块里的 `use tauri::{AppHandle, Emitter};` 都是死导入（含 tests）。
4. `media_compat` 测试里的 `crate::local_update::no_links` 跨层后必须就地删掉。
5. `media_compat` / `video_compat` 的两个失败是**环境性**的（缺随包 ffmpeg 媒体组件），
   与迁移无关，报错文案「缺少媒体兼容组件」。

### 4.2 Slint 布局（按踩坑次数排序）

1. **固定尺寸子项默认贴顶**：`HorizontalLayout` / `VerticalLayout` 的 `cross-axis-alignment`
   默认 `stretch`，图标 / 封面 / 按钮写死 `width` + `height` 拉伸不了，就被钉在行顶部 ——
   表现为「侧栏图标、播放三角、专辑封面全部往上飞」。行布局要显式
   `cross-axis-alignment: center`。
2. **但需要撑满的整行必须写 `stretch`**：根内容行（侧栏 + 主区）、听歌页主体如果被
   `center`，整页会塌成一条居中的窄带（踩过一次，整页内容只剩中间一小块）。
3. **`alignment: start` 会关掉 `horizontal-stretch`**：布局里放
   `Rectangle { horizontal-stretch: 1 }` 当弹簧，只要外层写了 `alignment: start`，
   弹簧不展开 → 计数「110 首」贴到页签旁边。要弹簧就别写 alignment。
4. **布局内子元素不能设 `x` / `y`**：编译直接报
   `The property 'y' cannot be set for elements placed in this layout`。非布局父
   （裸 `Rectangle`）里可以设，但**组件定义体内访问不到 `parent`**
   （`Cannot access id 'parent'`），只能在每个调用点写
   `x: (parent.width - self.width) / 2`。
5. **Text 想出省略号必须靠布局拉伸**（`horizontal-stretch: 1`）：写死
   `width: parent.width` 在布局里会被忽略，长句直接硬裁、没有「…」。
6. **Text 的 `y` 在容器里可能被吃掉**（页签文本设 y 不生效），改用带 `padding-top`
   的 `VerticalLayout` 顶位置。
7. **表达式里没有 `if {} else {}`**，三元用 `cond ? a : b`；把 `if (…) {…} else {…}`
   塞进函数参数会语法错误。
8. **`ListView` 的 `for` 循环拿不到下标**：序号 / 唯一键 / 队列位置必须由 Rust 模型
   带下来（`TrackRow.no` / `id` / `pos`）。
9. **跨文件循环 import 直接报 `Recursive import`**：共享结构体（`TrackRow`）要抽成
   独立文件 `track-row.slint`。
10. **Rust 要用的全局必须从入口文件 `export { Theme }`**，只 import 不导出时
    `ui.global::<Theme>()` 找不到类型。
11. **组件拿不到宿主尺寸**：`Card` 里写标题、实例里再塞内容会两层重叠（同一 Rectangle
    只能有一个布局子），改用 `@children` 占位。
12. **根 Window 尺寸听布局的**：有布局时 `preferred-width` 会被布局压过（窗口变成 1100
    而不是 1322），必须显式 `width` / `height`；且显式 `height` 与 `min-height` 同写报
    `Cannot specify both 'height' and 'min-height'`。
13. **`ui.as_weak()` 可跨线程，但 `AppWindow` 非 Send**：move 进
    `invoke_from_event_loop` 报 `Cell<u32> cannot be shared between threads`。后台线程
    只发引擎命令，UI 更新统一走 `slint::Timer` 轮询。
14. `slint::Image` 可 Send，能放进 `Mutex<HashMap<…>>` 做封面缓存，列表重建不重复解码
    JPEG（110 行 × 每次切换都解码会明显卡）。
15. 文字图标用 `Segoe Fluent Icons` 字体比逐个画 `Path` 省一个数量级的工作量，
    `Glyph` 组件已封装（glyph + size + tone）。

### 4.3 窗口与系统集成

1. `Window` 支持 `no-frame` / `resize-border-width` / `WindowMoveArea`（拖动）；
   窗口控制走 Rust `set_minimized` / `set_maximized`；**关闭没有 Rust API**
   （`request_close` 不存在），用 `slint::quit_event_loop()`。
2. `SystemTrayIcon` 是**顶层组件**（`inherits SystemTrayIcon`，不能塞进 `Window`），
   且需要 Cargo feature `system-tray`；`Menu` / `MenuItem` / `MenuSeparator` 直接写在里面。
3. `always-on-top` 可用（桌面歌词窗）；`Window` 组件同样访问不到 `parent`。
4. 透明窗口在 Windows 上未验证，桌面歌词先用「深色小条」不透明形态落地。
5. 自绘窗口没有原生毛玻璃与 `backdrop-filter`，壁纸 / 歌词的模糊层后续用「缩放底图 +
   多层半透明」近似，或接 Win32 `DwmEnableBlurBehindWindow`。

### 4.4 验收与工具

1. **正式版开着 WASAPI 独占时，Slint 版连共享流都打不开**（`status=output-unavailable`），
   UI 验收用 `SONORA_SLINT_MOCK` 合成播放状态驱动。
2. **正式版独占 `library.redb`**，测试库只能从备份取；启动必须 `relocate_cached_covers`，
   否则封面路径还指向旧便携包（`exists=false`，整页没封面）。
3. **截图抢不到前台会拍到别家窗口**：截图前临时 `SetWindowPos(HWND_TOPMOST)`，
   截完撤销；副窗口（桌面歌词）按标题查找（`capture-by-title.ps1`）。
4. **脚本插件加类型（Add-Type）会被安全策略拦**，必须写成 `.ps1` 文件再用 `& 路径` 调用。
5. **像素对齐不要目测**：用 `scripts/measure_ref*.py`（PIL 扫 bbox / 颜色跳变）量参考图
   锚点，改完再量一遍对比；局部细节用 `scripts/crop.ps1` 放大 2 倍看。
   已知锚点（参考图 1322×862）：标题 (234,75)、胶囊 (234,208)、封面1 (273,309)、
   封面2 (270,371) → **行高 62 不是 64**、播放条封面 (18,795)、侧栏边框 x=201、
   进度线 y=782 高 4px、徽章是格式缩写 `FL` 且色值 `#34c759`。

## 5. 验证与对照手段

- **新旧同屏对照**：`scripts/capture-window.ps1` 启动指定 exe 并截图（支持 `-DataDir`
  指定数据目录）；`scripts/capture-existing.ps1` 截取正在运行的正式版窗口，两图并排比对。
- **测试数据**：`D:\SONORA 声屿\slint-test-data`（从现役便携包复制的 data，去掉
  webview/backgrounds/scenes，约 1.3G；`library.redb` 取自 `数据备份/回滚-0.6.1-*`）。
  正式版运行时会独占 `library.redb`，所以开发一律指向这份副本：
  `SONORA_DATA_DIR=D:\SONORA 声屿\slint-test-data`。
- **开发期环境变量**（只影响 Slint 壳，正式发行不会设）：
  | 变量 | 作用 |
  | --- | --- |
  | `SONORA_DATA_DIR` | 指定数据目录（与 Tauri 版同一约定） |
  | `SONORA_SLINT_TRACE=1` | 打印播放状态/封面路径到 stderr |
  | `SONORA_SLINT_VIEW=8` | 启动即进入指定视图（8 = 设置） |
  | `SONORA_SLINT_SETTINGS=<0-10>` | 启动即停在设置的第 N 个分页（0 外观 … 8 系统与关于、9 均衡器、10 投送与共享），截图用 |
  | `SONORA_SLINT_THEME=light` | 强制浅色启动 |
  | `SONORA_SLINT_MOCK=2` | 不碰声卡，用合成播放状态驱动界面（设备被正式版独占时用） |
  | `SONORA_SLINT_DEMO=2` | 先切共享输出、静音播放第 2 首并展开听歌页 |
  | `SONORA_SLINT_LISTEN=1` | 启动即展开听歌页（配合 `MOCK` 做无声截图） |
  | `SONORA_SLINT_BG=vinyl/0..9` | 临时指定听歌页背景模式（cover/large/vinyl/disc/halo/letter/river/mist/star/skin），不写回设置 |
  | `SONORA_SLINT_TRANSLATION=0/1` | 临时指定歌词翻译开关，不写回设置 |
  | `SONORA_SLINT_COVER_FS=1` | 启动即进封面全屏（验收用） |
  | `SONORA_SLINT_RESUME=1` | 启动时恢复上次会话（默认关闭，避免和正式版抢声卡） |
- **测试**：`cargo test --lib`——`sonora-core` 350 passed / 1 failed（`media_compat`
  需要随包 ffmpeg 媒体组件，环境性失败，与迁移无关）、`src-tauri` 94 passed / 1 failed
  （同为 `video_compat` 缺媒体组件）。`npm test` 不涉及（前端 JS 未动）。

## 6. 后续顺序（按依赖排）

1. MV 列表与视频小窗（libmpv），整页转场动画。
2. 设置页深化：均衡器十段与设备曲线可视化、壁纸选择与毛玻璃手感、桌面歌词开关、
   快捷键、更新与资料包、缓存清理。
3. 系统集成：托盘（Slint 1.19 自带 `system-tray` feature）、媒体键（SMTC 已在
   `system_controls.rs`，需要从 Tauri 事件改成 Sink 事件）、单实例、文件关联。
4. 动态壁纸 / scene（需要自绘渲染 + DXT5 贴图）、视频小窗与 libmpv、桌面歌词独立窗
   （Slint 多窗口 + `no-frame` 透明窗）。
5. 导入扫描、标签工具、解密、DLNA 投送的命令层迁移（命令体几乎可原样复用，
   只需把 `State<AppState>` 换成直接持有 `AppState`）。

## 7. 已知差异

- 窗口圆角与阴影目前靠系统（`no-frame` 后为直角），正式版 Win11 有圆角；
  后续用 Win32 `DwmSetWindowAttribute(DWMWA_WINDOW_CORNER_PREFERENCE)` 对齐。
- 听歌页已按 Tauri 版迁到 `ui/listening-page.slint` + `src/palette.rs`：10 种背景构图、
  封面取色五档场景色、右侧 lyrics 面板、底栏控制、频谱都按 `app/listening.css` 与
  `scene-compositions.css` 的口径实现。歌词上下渐隐改为按「离当前句的距离」逐行降透明度
  （原版 mask-image），避开了 Slint 里同色渐变盖在场景光晕上的色带。
- 已支持：点歌词行跳转到该句、Esc 收起、空格播放/暂停、翻译开关、收藏、播放模式循环、
  桌面歌词开关、队列抽屉（内容窗格与频谱自动让位）、封面全屏（原生全屏 + 静止 3 秒隐藏控件）、
  10 种背景模式切换并落盘 `fullscreen_mode`。频谱由引擎 64 bin 插值成 128 根显示列，
  与 `visualizer.js` 同口径。
- 搜索框用的是 std-widgets 的 `LineEdit`，浅色主题下边框与产品其它控件略有差异，后续换成自绘输入框。
- 版式对齐以 `docs/screenshots` 外的现版截图为准：页签下划线、播放全部胶囊、图标组靠右、
  行内封面 36px + 徽章、操作列 hover 才出现、播放条顶部整宽细进度线。
- 桌面歌词是**不透明**小窗（深色圆角底）。Slint 的透明窗口在 Windows 上需要额外验证，
  先按「小条」形态落地；真正的透明穿透版后续接 Win32 分层窗口。
- Slint 文本要出省略号必须让 Text 在布局里**拉伸**（`horizontal-stretch: 1`），
  给 Text 写死 `width: parent.width` 在布局里会被忽略，长句会被硬裁切。
- 托盘与关闭到托盘已接（`SystemTrayIcon` 顶层组件，需 `system-tray` feature）。
- 设置页的开关落地：主题、关闭到托盘、WASAPI 独占、无缝衔接、桌面歌词、减少动态效果、
  侧边栏分页（写回 `sidebar_items` 并即时反映到左栏）、ReplayGain / 硬件加速 / 启动扫描 /
  同曲合并 / 插件启用（都只落设置）。其余控件（壁纸、EQ 拖拽、插件导入、文件关联、资料包、
  投送）按参考图给出实体形态，但尚未接内核命令，属只读/占位。

## 8. 设置页还原（2026-12-11）

目标：把「内嵌在内容区的三页签设置」改成 Tauri 版的双栏设置页，逐页对齐
`C://Users//Administrator//Downloads//参考` 里的原版截图（1920 宽截屏，非长截图页为 1:1，
长截图只用来取文案与分页结构）。

### 版面结构

- 设置不再是内容区里的一个视图，而是**顶层三栏变化**：`app-window.slint` 里
  `if root.current-view != 8 : Sidebar` / `if root.current-view == 8 : SettingsNav`，
  两者都是 200px + 1px 右边线（原版 `--sidebar-w`）。
- `SettingsNav`（`ui/settings-nav.slint`）：padding 18/12、返回行 35 高、标题 22/600、
  分类项 38 高 radius 10、项间距 5、图标 17、字 12，分隔线上下 15/9（原版 20/14 再减 5 的 gap）。
- 内容列（`ui/settings-page.slint`）：滚动内容是 `sv.width` 宽，padding 32/44/24，
  分类页右内边距补到 920 列宽（`sv.width - 964`），两页整宽版面右内边距固定 44。
  卡片 22 内边距 / radius 14 / 1px 发丝线，卡间距 18，页头 36 高 + 42 到首卡（原版 22+20）。
- 页面文件：`settings-pages-general.slint`（外观/播放/歌词）、`settings-pages-library.slint`
  （音乐库/插件/后台）、`settings-pages-more.slint`（更新/格式/关于/均衡器/投送），
  共用控件在 `settings-controls.slint`。
- `Theme` 新增 `panel / chip / select-bg / metal-* / gold* / signal-green`，对应 CSS 里
  那些 `color-mix(in srgb, var(--bg) N%, transparent)` 的结果，页面里不再算混色。

### 这一轮踩到的 Slint 坑（都在本轮验证过）

1. **`visible: false` 在布局里仍然占位**：Sidebar/SettingsNav 要换成 `if cond : X {}`，
   卡片标题的金线/图标同理。用 visible 隐藏会让左栏留出 200px 空白。
2. **`alignment: start` 会关掉 `horizontal-stretch`**：需要撑满的行（设置行、FillRow、
   页头、StorageRowLine、投送两栏、快捷键行）一律不写 alignment；反过来，只放内容宽
   子项的行（TagLine）才写 `alignment: start`。
3. **继承布局的组件不能靠调用点给伸展**：`PageAppearance` 这类 `inherits VerticalLayout`
   的组件，`horizontal-stretch` 写在调用点无效；要么写进组件体，要么像 `EqBand` 一样
   由页面直接传 `band-w / band-h`（EQ 十段就是这么定宽 10% 的）。
4. **Rectangle 在布局里默认会被拉伸**：按钮 / 标签 / 徽章 / 开关这类小控件必须给
   显式宽度（`width: inner.preferred-width` 或固定值），否则会铺满整行。
5. **Text 的 padding 不生效**（只对布局元素有效）：需要留白的段落包一层
   `VerticalLayout { padding-top/bottom }`，`CardNote` 就是这么做的。
6. **ScrollView 会把比视口窄的内容居中**：所以 44 的内边距必须放在滚动内容里，
   放外层会让整列漂到中间（一开始整页右移 58px 就是这个原因）。
7. **卡片高度要跟内容走**：`height: body.preferred-height`，否则关于页那张卡会被
   滚动内容的高度差拉成一大块空白。
8. **ScrollView 内容宽度要写死 `sv.width`**，否则垂直滚动条出现时会左右跳。
9. `Flickable` 的 `viewport-width/height` 已废弃，改 `content-width/content-height`
   （听歌背景十张缩略图已同步换掉，构建无 deprecation 警告）。

### 二次校正（2026-12-11 早）：卡片偏大 / 位置偏差

用户用原版与 Slint 窗口叠放对比后指出「普通九页卡片整体偏大、部分位置不对」。
用 1:1 像素叠加测量定位到几个具体偏差并已修正：

- **侧栏整体下移 12px**：返回行下垫片 15→9、标题块 30→24、标题后垫片 17→14、
  分隔区 15/9→10/6。修后侧栏各项与原版对齐到 ±3px。
- **卡片标题区多 8px**：`SettingsCard` 标题行 30px（原版 h2 是 14px×1.6≈22px）
  → 22px，标题后垫片 16→14。修后卡片首行锚点对齐到 ±2px。
- **EQ 工具栏顺序错**：原版是「启用→平直→保存预设→删除预设→导入→导出→设置EQ」，
  Slint 之前把「设置EQ/导出/导入/删除/保存/自定义/启用」倒序排了，已按原版重排。
- **EQ 播放选项行控件被推到右侧**：原版标签固定左列、slider 短(≈160)紧贴、右侧留白；
  Slint 因 `SettingsRow` 的 label `horizontal-stretch:1` 把控件推到最右。
  给 `SettingsRow` 加 `controls-left` 开关（label 固定 114、整行 `alignment:start`），
  这五行开启后 slider 220→160，对齐原版。
- **投送页按钮样式**：「发现设备」「挂载」原版是白色实心主按钮，Slint 之前是描边，
  已加 `primary: true`。

### 验证

- `SONORA_SLINT_SETTINGS=<0..10>` + `scripts/capture-window.ps1` 逐页截图，
  存在 `slint-app/shots/`（已 gitignore）；长页用
  `%TEMP%\sonora-capture-scrolled.ps1`（先点击再滚轮，因为 `SetCursorPos` 不发
  `WM_MOUSEMOVE`，Slint 的指针位置会留在旧处——直接 mouse_event 点击会点空）。
- 像素对照：内容列左缘 245、卡片 245..1165、卡片顶 146、页头标题 26/650，
  与原版 1322 窗口下的 244..1164 / 145 一致。
- 二次校正后用 50% 叠加图（`%TEMP%\final_*.png`）逐页复核：歌词页侧栏各项对齐 ±3px、
  卡片首行 ±2px，播放页 select/信号条/页头基本单线无重影。

## 9. 前端功能缺口清单（2026-12-11 实时窗口复核）

> 这一节不再按"像不像"排，按"能不能用"排。状态：**A** 已接真实数据 / **P** 只有形态占位 / **C** 完全没迁。
> 顺序按每天实际使用路径：打开 → 听 → 管 → 设置 → 高级。

### P0 日常路径（先补）

| 功能 | 状态 | 对应原版模块 / 缺口 |
| --- | --- | --- |
| 播放条音量调节 | A | 56px 内联 `BarSlider` 已接 `set-volume`（P0-1，2026-12-11 下午） |
| 歌曲行「更多」与右键菜单 | A | `ui/song-menu.slint` + Rust `SongMenuCtl`：播放/下一首播放/加入队列末尾/收藏/复制完整路径/打开所在目录，行内右键与行尾 ⋯ 都能触发；行首 ▶ 播放中变暂停（P0-2，验收待用户双击确认） |
| 歌单增删改与导出 | P | 侧栏歌单能打开（`on-open-playlist`），但新建/重命名/删除/导出/拖入曲目都没有 |
| 搜索体验 | A/P | 搜索命令已接；搜索框用 std-widgets `LineEdit`，无高亮、无结果计数、无快捷键聚焦 |
| 播放模式与队列细节 | A/P | 模式可循环、队列可跳转/移除/清空；缺"下一首播放"、拖动排序、队列面板内搜索 |
| 听歌页控制 | A/P | 歌词点击跳转、Esc、空格、翻译开关、收藏、播放模式、桌面歌词、队列抽屉、封面全屏、10 种背景模式均已接；仍缺逐字歌词、歌词校准、自定义背景图的模糊与漂移动画 |

### P1 设置页（形态在、真实命令未接）

| 功能 | 状态 | 说明 |
| --- | --- | --- |
| 均衡器十段 | P | 十段滑杆有形态，`eq-bands` 读数由 Rust 带下来，但拖拽改 EQ / 预设 / 导入 IR / 设备曲线全未接 |
| 壁纸与 scene | P | 「选择壁纸」「模糊强度」只落设置文本；候选枚举、DXT5 场景渲染未迁 |
| 插件管理 | P | 启用开关落设置；插件扫描/导入/详情未接 |
| 文件关联 / 单实例 / 媒体键 | C | SMTC 在内核里，Slint 侧还没接成 Sink 事件 |
| 更新与资料包 | C | 检查更新、下载、备份/恢复入口未迁 |
| 桌面歌词样式 | P | 桌面歌词小窗能开关；字号/配色/描边设置页未接 |
| 缓存清理 | C | 原版"存储与恢复"里的清理按钮未接（Slint 只剩体积统计） |

### P2 高级视图（整块未迁）

| 功能 | 状态 | 对应原版模块 |
| --- | --- | --- |
| MV 列表与视频小窗 | C | `views/media.js` / `video-*.js`，libmpv 原生播放 |
| 标签工具 / 批量补全 / 解密 / 剪辑 | C | `views/repair.js` / `metadata-batch.js` / `decrypt.js` / `clip-editor.js` |
| DLNA 投送 | P | 投送页形态在，发现设备/挂载按钮未接内核命令 |
| 频谱报告 | C | `views/spectrum-report.js` |

### 本轮已修的三个「不能用」（不属于外观）

1. **文字/图标发糊**：根窗口此前没有指定 `default-font-family`，大量 `Text` 落到 Slint 系统默认字体；
   根窗口显式设 `Theme.font-face`，并把字体从 `Microsoft YaHei` 改为 `Microsoft YaHei UI`，与原版 UI 字体口径一致。
   Skia 渲染器实验因下载 skia-binaries 返回 502 且本机无 LLVM，已回退；软件渲染器对照无实质提升，也回退。
2. **进度条从中间扩散**：`SeekBar` 的三块子 `Rectangle` 没写 `x`，Slint 会把它们居中。
   像素实测旧行为是轨道 x=60..1261、填充 x=189..1132；显式 `x: 0px` 后填充从 x=60 起。同时补了 `moved` 拖动。
3. **列表滚动条假条**：自绘 thumb 没有 `TouchArea`，且贴在列表容器右缘。
   现在 thumb 可点击/拖动（写 `list-view.content-y`），并按调用方 padding 把条推到窗口边缘
   （`TrackTable.scrollbar-offset`，ListPage 19px / LibraryPage 23px）。


## 10. 歌手页 / 专辑网格 / 歌单详情页样式迁移（2026-12-11）

参考原版 `app/js/views/library-browser.js`（专辑网格、歌手列表、字母索引）、
`app/card-design.css`（.album-tile、.artist-alpha）、`app/styles.css`（.playlist-hero、
.pt-* 行样式）与 `features.css`（.entity-page），把曲库页的专辑/歌手页签和集合详情页
（view 9）从通用占位列表换成了与原版同形的实现。

### 专辑页签 → `slint-app/ui/album-grid.slint`

- Slint 1.19 **没有 GridView**，用 `Flickable` + `for tile[i] in rows` 手动排布；
  列数按 CSS `auto-fill minmax(155px,1fr)` 等价算式随宽度自适应，列宽均分（1fr）。
- 双形态卡片（原版注释：样式只由内容决定）：
  有封面 → `.tile-embed`（标题/曲目数压在封面底部的黑色渐变里，34/12/11 内边距）；
  无封面 → `.tile-monogram`（`album_initials` 缩写字 + accent 渐变底，radial 光斑取居中近似）。
- hover：translateY(-3px) + accent 描边 + drop-shadow（对应 card-design.css 的 hover 规则）。
- 滚动条复用 track-table 的自绘 6px 细条，右缘偏移 23px。
- 坑：`clip` 只能落在 Rectangle 上（Flickable 不行）；delegate 里不能声明 `col`/`row`
  属性名（与 GridLayout 内置属性冲突），改名 `tile-col`/`tile-row`。

### 歌手页签 → `slint-app/ui/artist-list.slint`

- 字母分段头（`.artist-letter-head`：11px/700、字距 .14em、accent 色）在换字母处插入；
  行体 `.artist-row`（padding 12/16/12/40、gap 18、54px 圆头像、hover bg）。
- 组间分隔线画在条目自己的 8px 底部间隔带中间（与原版 `::before` 画在后者上方 4px 像素等价），
  由 Rust 侧按「下一位还是歌手」打 `separator` 标记。
- 右侧字母索引栏 `.artist-alpha`：绝对定位右缘 12px、竖直居中、竖排 24 个字母；
  点击直达分段（`lv.content-y = -(offset-8px)`），滚动时高亮当前分段
  （`scroll-pos ∈ [offset, end)`，offset/end 由 Rust 算好随 RailLetter 传下来）。
- 行高常量与 Rust 侧口径一致：字母头 30+8=38，歌手行 78+8=86（注释双写）。

### 集合详情页 → `slint-app/ui/collection-page.slint`（view 9 由 ListPage 换入）

- **歌单**（kind=0）：`.playlist-hero` —— 168px 封面（radius-m + shadow，缺省渐变底 + 54px 图标）
  + kind 标签（11px、字距 .08em）+ 27px 标题 + 「N 首歌曲 · 总时长」 + 播放全部主按钮；
  无返回行（侧栏歌单列表常驻，与原版一致）。
- **专辑/歌手**（kind=1/2）：`.entity-top` 返回行（34px icon-btn + muted 标签）+
  `.entity-hero` —— 专辑 198px 方形 / 歌手 210px 圆形头图 + kicker + 40px 标题
  （原版 clamp(25px,3vw,40px) 在 1322 窗口下的近似）+ 播放全部。
- 歌曲列表沿用 TrackTable；副标题改为「N 首歌曲 · fmt_ms(总时长)」。

### 数据层（`slint-app/src/main.rs`）

- 专辑分组改按拼音序（`library::pinyin_cmp`），行结构换成 `AlbumTile`
  （含 `monogram`，与原版 `albumInitials` 同口径）。
- 歌手分组按拼音排序后构建 `ArtistEntry`（含字母头条目）与 `RailLetter`（offset/end 为内容 px）；
  详情页映射 `collections` 扩为 (标题, 副标题, 曲目 ids, 封面) 四元组。
- 新增 `duration_of(ids)`；`open_collection`/`open_playlist` 设置
  `collection-kind`（0 歌单 / 1 专辑 / 2 歌手）与 `collection-cover`。

### 内核助手（`crates/sonora-core/src/library/mod.rs`）

- `artist_initial`：原版 `artistInitial` 的 Rust 口径。zh-CN 排序器无等价物，
  用 GB2312 一级汉字「编码顺序即拼音顺序」的等价关系：首字与 23 个参照字（ALPHA_SAMPLES）
  都编成 GB18030 比字节序。二级字库（生僻字）会统一落到最后字母段，已知近似。
- `pinyin_cmp`：GB18030 字节序全名比较（拉丁名在前，与 zh collator 方向一致）。
- `album_initials`：汉字取前两个，否则分词取首字母，与原版 `albumInitials` 同口径。
- 附三个单测：`artist_initial_matches_pinyin_segments` / `pinyin_cmp_orders_names_like_zh_collator`
  / `album_initials_follows_original_rules`。

### 顺带修复

- 会话期间 `listening-page.slint` 被另一会话并行改写，途中留下的
  `for x : if cond : E`（Slint 不支持 delegate 直接跟条件元素，已包一层高度受控容器）、
  `(x) % 360`（用 `Math.mod`）两处语法错误已顺手修复并注明。
- 验证方式：组件语法用独立工程单独编译通过（`D:/SONORA 声屿\ui-check`，临时、可删）；
  主工程构建被并行会话的 listening-page 改写反复阻塞，最终合并状态以后续构建为准。
  页面像素对照（截图叠图）待 GUI 验收时补做。

## 11. 歌曲右键菜单（P0-2，2026-12-11 傍晚）

对照原版 `song-actions.js`（compactSongMenu：图标条 + 竖排行）做的 Win11 风格右键菜单，
P0-2 的行级交互补齐：

### 实现

- **`ui/song-menu.slint`（新）**：`SongMenu`（PopupWindow，244×179，bg-elevated +
  hairline 边框）+ `SongMenuCtl` 全局。菜单结构 = 顶部三瓷砖（播放/下一首/收藏，
  50px 竖排图标+10px 标签）+ 分隔线 + 三行（加入队列末尾/复制完整路径/打开所在目录，
  36px 图标行）。收藏瓷砖用 `Theme.danger` 标红、`supported:false` 时禁播。
- **触发**：`track-table.slint` 行 `TouchArea.pointer-event`（右键 up）与行尾 ⋯ 按钮
  `SongMenuCtl.open(row.id)`；行首 ▶ 按钮接了 TouchArea（播放中的行调 `toggle-playing`
  → `toggle()`，其余 `activate(id)`），行 hover 高亮把两个小按钮的 has-hover 并进条件
  防指针进入按钮时行底色闪烁。
- **Rust（main.rs）**：`SongMenuCtl.on_open(id)` 同步做四件事——GetCursorPos 取光标
  物理位置换算逻辑坐标（clamp 到窗口内 8px 边距）、写回 `liked/supported`、把
  「曲目 id + 打开时所在视图的播放顺序」存进 `App.menu_ctx`（与原版 playFrom 的队列
  语义一致：收藏页/排行页里播的是该视图顺序）、`invoke_show_song_menu()` 弹出。
  六个动作回调走 `EngineCommand::Play/Enqueue{next}`、db stats、win32 剪贴板、
  `explorer <目录>`。win32 模块（剪贴板 CF_UNICODETEXT + GetCursorPos）沿用 dwmapi
  的 extern 声明风格，不加依赖。
- **转发链**：ListPage/LibraryPage 新增 `toggle-playing` 回调转发到根 `toggle()`；
  app-window 声明 popup 并绑定 `x/y: SongMenuCtl.menu-x/y`。

### 本轮踩到的 Slint 坑（都已验证）

1. **全局回调不能在 .slint 组件体内实现限定名连接**：`SongMenuCtl.open(...) => {}` 写在
   app-window 里直接 Parse error（解析器 `parse_callback_connection` 只吃单标识符，
   `Global.fn` 落兜底报错分支）。全局回调必须 Rust 侧 `ui.global::<T>().on_x()` 实现，
   .slint 只能调用它们。
2. **全局句柄在闭包里要重新取**：`ui.global::<T>()` 返回的句柄借用了组件，
   存进闭包会和 `ui`/`app` 的 move 冲突；闭包内用 `app.ui.global::<T>()` 现取现用。
3. **PopupWindow 的 x/y 不能从外部回调赋值**（"Cannot access property ... inside of a
   Window from enclosing component"），只能声明处绑定：绑到全局属性、Rust 写属性后
   `invoke` 一个只调 `song-menu.show()` 的普通回调。
4. **ListView 内 `absolute-position` 少算祖先偏移**：传 `(absolute-position + mouse)`
   打开菜单实测整体左移约 52px（y 却精确）。菜单定位改用 Rust `GetCursorPos` +
   `window.position()/scale_factor()` 换算，不再依赖 absolute-position。
5. 工具链：`sonora-launch.ps1` 的 Start-Process 加 `-RedirectStandardError` 会因环境里
   HTTPS_PROXY/https_proxy 大小写重复键直接抛异常（换 cmd /c 重定向可绕）。

### 验证

- `cargo build --manifest-path slint-app/Cargo.toml --offline` 通过（构建期间并行会话
  的 listening-page 改写两度阻塞，最终以其稳定为准）。
- 截图：`slint-app/shots/menu-step2.png`（菜单形态：瓷砖 + 三行，位置跟随右键点）、
  `menu-open2/3/4.png`（偏移测量用）。菜单动作的端到端（入队/收藏/复制）待用户
  双击验收——脚本化点击与并行会话抢前台，不再自动化。
- 打开所在目录目前退一档只开父目录（explorer /select 与带空格路径的命令行拼接易坏），
  后续若要精确选中再换 Shell 实现。

## 12. 引擎提示条（toast，P0 补齐 2026-12-11 晚）

起因：用户遇到「播放不了」——实为原版 Tauri 进程占着独占音频端点，Slint 版播放失败
却**全程静默**。引擎早已把失败原因写进 `PlayerState.notice`，Tauri 侧走 `#toast-dock`，
Slint 侧此前只在 `SONORA_SLINT_TRACE` 里打印，等于没有。

### 实现

- **`ui/toast.slint`（新）**：单条提示。宽 `min(440, max(180, 内容宽))`、高跟内容、
  `bg-elevated` + `Theme.border` hairline + `radius-m`、13px 文案、`wrap: word-wrap`。
  显隐走 `opacity` 的 `animate`（`reduce-motion` 时为 0ms），`visible: self.opacity > 0.001`
  保证淡出期间仍绘制、动画结束才移除。
- **`ui/app-window.slint`**：新增 `toast-text` / `toast-shown` 两个 in 属性；`toast` 实例化在
  QueuePanel 之后（最上层），`x = width - self.width - 20`、
  `y = height - Theme.player-h - 20 - self.height`，与原版 `#toast-dock`
  （right 20 / bottom player-h+20）同位。
- **`src/main.rs`**：`App` 加 `notice_seen` + `notice_ticks`；`tick_notice()` 在 100ms 的
  `tick()` 里比对 `state.notice`，文案变化才弹（引擎自身对同文案有去重，这里再挡一层
  清空前每帧刷新计时），`SHOW_TICKS = 45` ≈ 4.5 秒后收起；引擎把 notice 清空时立即收。

### 验证

- `cargo build --manifest-path slint-app/Cargo.toml --offline` 通过。
- 端到端（独占被占 → 弹提示）需用户双击重启后复现，未自动化。

### 备注

- 只做了单条，原版的多条队列（4 可见 / 超出折成「还有 N 条」）未迁；后续要补时在
  `tick_notice` 里改成环形队列 + dock 列布局即可。
- 排查同类「静默失效」时先看 `state.notice`——引擎的失败原因几乎都在这条通道上。

## 13. 歌单管理（2026-12-11 夜）

把「歌单只能点开、不能建」这条 P0 缺口补上。范围：新建 / 重命名 / 清空 / 删除 /
导出 / 从歌曲右键菜单加入歌单。**智能歌单构建器**（`SmartRule` 表单 + 预览）仍留在
原版，台账 `playlists.003` 未动。

### 新增文件

- `ui/playlist-menu.slint`：侧栏歌单右键菜单（190×152），四行
  「重命名 / 导出 / 刷新智能歌单｜清空 / 删除」。全局 `PlaylistMenuCtl` 与
  `SongMenuCtl` 同构：`open(id)` 进 Rust 记上下文 + 按光标定位，动作走各回调。
- `ui/dialog-popups.slint`：三个弹层共用 `Sheet` 外壳（全窗遮罩 + 居中卡片）：
  - `PromptDialog`（400×196）：标题 + 标签 + `FieldBox`（36px 描边输入）+ 错误行 + 取消/确定；
  - `ConfirmDialog`（392×176）：清空 / 删除二次确认；
  - `PlaylistPickDialog`（460×520）：歌单列表（封面 + 名称 + 曲数）点击即加入，
    底部「新建歌单并加入」。**单独成文件**的原因与 `mv-popups.slint` 相同：
    `LineEdit` 的 `ContextMenu` 若内联进 `AppWindow` 会破坏 `Send/Sync`。

### 接线

- `Sidebar`：「我的歌单」右侧 `+` 原来是个空 `TouchArea`，现在接 `new-playlist()`；
  歌单行加 `pointer-event` 右键（`PointerEventButton.right` + `PointerEventKind.up`）
  触发 `playlist-menu(id)`。
- `app-window.slint`：根上新增 `prompt-* / confirm-* / pick-*` 属性、
  `show-prompt / show-confirm / show-playlist-pick` 回调与三个 PopupWindow 实例；
  歌单详情页 hero 加「导出」按钮（`kind == 0` 才显示）。
- `src/main.rs`：`App` 新增 `pl_ctx / current_playlist / prompt_kind / confirm_kind /
  pick_ids`，五个方法 `create_playlist / rename_playlist / clear_playlist /
  delete_playlist / export_playlist / add_ids_to_playlist`；`PromptKind` 三分支
  （新建 / 重命名 / 新建并加入）决定提交后干什么。
- 导出：M3U8（`#EXTINF` + 绝对路径，可直接导入其它播放器）+ 文本清单（与原版
  `playlist-export.js` 的 `textOf` 同口径）落到 `<data>/exports/`，导完打开文件夹。
  保存对话框（原版 `saveExportFile`）、分享图渲染仍未做 → 台账记 `part`。
- 提示复用引擎 toast 通道（`flash()` 写 `toast-text` + `notice-ticks=45`）。

### 本轮踩到的 Slint 坑

1. **`PopupWindow` 的 `width` / `height` 在组件体里读不到**：给弹层写
   `width: root.width` 拿到的是 0，遮罩塌成一团（标题和输入框跑到窗口左上角、
   卡片剩一个空壳）。修法：弹层用 `overlay-w / overlay-h` 显式属性，
   由 `AppWindow` 实例化时传 `root.width / root.height`（`root` 指 AppWindow）。
2. **组件定义体访问不到 `parent`**：`Sheet` 的根属性写 `width: parent.width` 直接
   编译报 `Cannot access id 'parent'`，只能靠上面那对属性传入。
3. **`close-policy: close-on-click`**：菜单点任意一项自动收起。默认策略是
   「点外面才关」，不改的话菜单会赖在屏幕上（歌曲菜单此前一直如此）。
4. **`ListView` 要显式 import**：`std-widgets.slint` 里 `LineEdit` 与 `ListView` 分开列，
   只 import 前者时 `Unknown element 'ListView'`。
5. 弹层内 `LineEdit` 的 `accepted` 回调可直接当回车提交（原版 `bindSingleLineSubmit`）。

### 验收

- `cargo build --manifest-path slint-app/Cargo.toml --offline` 通过。
- `SONORA_SLINT_DIALOG=prompt|confirm|pick` 是新增的开发开关（正式发行不设），
  启动 400ms 后自动弹出对应弹层，配合 `scripts/capture-window.ps1` 截图做版式对照。
- 端到端（新建 → 侧栏出现 → 右键重命名 → 删除回退音乐库）需用户双击验收：
  脚本化点击与并行会话抢前台，不再自动化。

## 14. 听歌页完整迁移（2026-12-11 晚）

迁移台账里「听歌页（播放详情）」的 28 条按「先能听、再能调、最后能换」一次做完，
不再分批：本轮把 9 条 todo 与 6 条 part 全部落地，剩余 done 项回归验证。

### 14.1 歌词跟随与「回到当前句」（np.007–009）

原版是 `lyric-follow.js` + `lyric-scroll.js` 两个模块：用户滚轮/触摸/中键/键盘
算「人工浏览」，`LyricFollow` 在 3 秒静默或重新播放后自动回跟，回跟按钮
（`#npf-return-current`）只在人工浏览期间出现。

Slint 侧**没有搬 ListView**：

- `ListView` 的 `content-y` 是 `in-out`，用户滚轮/拖动时内部会直接写它，
  外部那条「`content-y: active * 行高`」的绑定会被打断——之后当前句再变，
  列表纹丝不动，且没有任何报错。这是「自动跟随只灵一次」的根因。
- 改成裸 `Rectangle`（`clip: true`）+ 内容容器 `y: -scroll-y`，滚动位置只有一个真源
  `LyricDrum.scroll-y`；`TouchArea` 同时管点击跳句、滚轮（`scroll-event`）与拖动
  （`pointer-event` + `moved`）。
- 定位：`active * row-h + row-h / 2 - height * 0.41`（原版 ratio `.41`），并 clamp 到
  `0 .. content-h - height`；首句与末句自然贴边。
- 滑动：16ms `Timer` 做指数缓动（每帧 `0.22` 收敛，差 <0.6px 停），不用 `animate`
  ——`animate` 中途用户再滚会与手动位置打架，指数缓动可以随时被接管。
- 人工浏览：滚轮、拖动、点击行都置 `manual = true`；页面重新展开
  （`changed page-open`）与切歌（`changed lines`）清零；窗口尺寸变化时若未在浏览
  直接重落位。
- 回跟按钮在 `LyricDrum` 内、歌词底部 20px，`if manual && lines.length > 0` 才绘。

实测：滚轮 4 格 → 列表滚动、按钮出现；点按钮 → 回当前句、按钮消失
（`shots/np-wheel2.png` / `np-follow2.png`）。

### 14.2 行高、双语与逐字（np.011 / np.015）

- 跟随的精确落位依赖**每行等高**，所以行高固定 46px（单语）/ 78px（双语），
  与 `listening.css` 的 `font-size*1.3 + 18px` 口径一致。
- 代价：超长句不再折行增高，而是**单行省略**（`wrap: no-wrap` + `overflow: elide` +
  `clip: true`）。原版长句会撑高整行，Slint 里那样做会让「当前句居中」的定位漂移。
  已知差异，记在 §14.8。
- 双语：原文与译文各占半行（`LineBody` 里两个 `Text`），译文同字号、透明度 0.8
  （原版 `.bilingual .lyric-translation` 是 `1em`）。
- 逐字：原版是 `background-clip: text` + `--word-progress`。Slint 没有按字形裁剪，
  改成「已唱层裁切」——底层是未唱色（`scene-lyric` 55% 混 `scene-base`），
  上层是 `scene-lyric` 的同一段文本，整层按 `行内进度 × 行宽` 水平裁切，
  再给 `width` 加 120ms 线性动画，100ms 的时钟节拍看起来是连续推进。
  进度 = `(clock - start) / (next - start)`，`start/next` 由 Rust 按行下发。
- `word_mode` 设置（`逐字优先` / `整行高亮`）直接切上面那条 `width` 绑定：
  整行模式就是全宽。

### 14.3 封面收起（np.017）

原版 `listening-layout.js` 的 `listening-compact`：点封面（或队列打开）把封面缩成
左上 64px、歌词移到全宽。Slint 里做成页面内部状态 `compact`：

- 大封面点击区（`!compact && !single-col` 时存在）→ `compact = true`；
- 左上小封点击 → 回展开；
- 歌词面板 `x = 32`、`width = stage-w - 96`，`SongHeader.pad = 84`（标题与小封右缘对齐）；
- `compact` 下隐藏专辑/标签行（空间不够，与原版 compact 视觉一致）。

### 14.4 歌曲信息区（np.018 / np.019）

- 标题 17px（原版 `clamp(17,1.15vw,23)` 在 1322 宽落到下限）、歌手 12px、专辑 11px。
- 结构从 `VerticalLayout` 改成绝对定位：歌手/专辑各自要盖点击区，
  **`TouchArea` 在布局里不能设 `x/y`**，只能放在裸 `Rectangle` 下。
- 歌手点整行进歌手页、专辑点左侧 200px 进专辑页（`open_entity` 按标题在
  `collections` 里找 `album:` / `artist:` 主键；收藏/最近播放的 `fav-*` 副本键
  不以这两个前缀开头，不会被误选）。
- 标签 chips：`QualityMark`（`badge_of` 的 tier）+ 格式 / kHz / 位深 / 流派 / 年份，
  11px、透明度 0.6。原版这两行被 `listening.css` 的 `display:none` 关掉了，
  Slint 侧按台账要求显示出来。

### 14.5 顶栏与「更多」（np.028）

- 顶栏右侧：背景 / 状态标签 / 歌词设置 / 更多 / 覆盖全屏 / 分隔 / 最小化 / 最大化 / 关闭。
- **`alignment: end` 的坑**：在「绝对定位 + 显式 width」的 `HorizontalLayout` 里，
  end 对齐不会把整组推到右缘，而是把内容按自身宽度排，结果窗口控制被推出屏幕。
  改成算好总宽（7×32 + 1 + 8×gap + 可选状态文本 152）用 `x = width - 22 - 总宽`。
- 更多菜单（`sheet == 1`，四个子页）：
  - 主菜单：播放工具（速度/睡眠定时）/ 声音与输出（直达设置 EQ 页）/
    歌词（设置、桌面歌词、下载、导出）/ 歌曲与文件（打开目录、复制路径、
    补全封面置灰）/ 评分（1–5 星 + 清除）/ 后台控制（设置后台页）。
  - 子页在主菜单卡片内切换（`menu-page`），返回项固定最后一行。
- 菜单/面板是页面内的浮层（不是 PopupWindow）：听歌页本身就是整页覆盖层，
  内部浮层不受 Windows 弹窗定位与 ACL 影响，也不要 `close-policy`。

### 14.6 歌词设置与歌词来源（np.012–014）

- 设置面板（居中 400×300）：状态行（`原生逐字 / 模拟逐字 / 行高亮 · 延迟 +0.3s`）+
  时间校准（− / 值 / ＋ / 归零）+ 来源下载 + 导入文件。
- 长按连发：按下 0.42s 后每 0.12s 一步（两个 `Timer` 叠在 `pressed` 上），
  点按仍是一次 ±0.1s；`repeat-armed` 抑制连发结束那一下多出来的 `clicked`。
- 校准落盘走 `sonora-core::lyrics::save_for_record`：**后台线程**写
  （`WRITE_LOCK` + 读旧 delay 再写），主线程只改内存副本与读数，写完置
  `lyrics_reload`，下一次 tick 重读。连发时不重建整屏歌词模型（只清活动行缓存），
  否则每秒 8 次重建整列会闪。
- 导入：`dialog_dirs::dialog(LYRICS_IMPORT).add_filter(...)` 在后台线程弹框，
  `parse_format` 解析后写回缓存，保留原 delay。
- 导出：写音频同目录 `<文件名>.lrc`，已存在则 `<文件名>.sonora.lrc`（不覆盖手改歌词）。
- 来源与下载（520×460）：插件 `lyrics_search` 搜索 → 候选列表（标题/歌手/来源/时长）→
  点击下载（`lyrics_fetch`）→ 保存并重载。无插件时按钮可见、提示
  「在线歌词由扩展插件提供」。
- 面板根加了一层不做事 `TouchArea`：否则点面板空白会穿透到遮罩，直接关掉面板。

### 14.7 Rust 侧改动（`slint-app/src/main.rs`）

- `LyricRow` 增加 `start-ms / next-ms`（行内进度窗口，末行按 +4s 兜底）。
- `lyric_clock(state.position_ms)`：`position + offset - user_delay`，与 core 的
  `active_line_index` 同口径；tick 里每 100ms 写 `lyric-clock`。
- `lyric_timing_label()`：原生逐字 / 模拟逐字 / 行高亮 + 延迟读数。
- `np_tags(track)` / `now-tier`：格式、kHz、位深、流派、年份 + 质量档位。
- `sync_lyrics` 额外写 `lyric-translation-available`（有无译文，决定「译」按钮）、
  `plugins-ok`、`lyric-delay(-text)`、`lyric-timing-label`。
- 新方法：`adjust_lyrics_delay` / `reset_lyrics_delay` / `export_lyrics` /
  `import_lyrics` / `search_lyrics` / `apply_lyric_pick` / `open_entity` / `np_action` /
  `notify`（复用 toast 通道）/ `now_track`。
- 搜索与下载都在线程里跑（`Arc<Mutex<Vec<Candidate>>>` + `AtomicI32` 状态 +
  `Mutex<String>` 提示），tick 里同步成 `[NpPick]` 模型与状态码（0 空闲 /
  1 搜索中 / 2 有结果 / 3 空 / 4 失败）。
- Esc：先 `listening-page.dismiss-sheet()`（关浮层），再收起整页。

### 14.8 已知差异（本轮取舍）

1. 长句单行省略，不折行（见 §14.2）。
2. 逐字是「按水平进度裁切整层文本」，不是逐字形填充；换行行（已不折行）无影响，
   但词边界与字形边缘不完全对齐。
3. 落川/信笺的「瀑落」「模糊墨迹」仍是静态近似（旧有限制）。
4. 音量仍是点击静音/恢复，没有内联滑杆（原版是 popover；播放条那条 56px 滑杆未搬进听歌页）。
5. 更多菜单里的「补全 / 更换封面」依赖插件，置灰；「评分」只写统计库，列表未显示星。
6. 背景模式面板的缩略图仍是抽象色块（原版是 CSS 小样）。

### 14.9 验证

- `cargo build --manifest-path slint-app/Cargo.toml --offline` 通过。
- `SONORA_SLINT_DEMO=2 SONORA_SLINT_LISTEN=1 SONORA_SLINT_BG=cover` 启动实测：
  - 双列版式：封面 bbox `(199,251)-(540,592)`（341²，= `min(26%, …)`），
    歌词左缘 709、行带间隔 46/78，与 `listening.css` 口径一致；
  - 滚轮 4 格 → 滚动 + 回跟按钮；点回跟 → 回到当前句；
  - 点封面 → compact（小封 64px、歌词全宽）；点小封 → 还原；
  - 背景面板 10 个缩略图；更多菜单 6 项 + 歌词子页；
  - 歌词设置：＋×3 → `+0.3 秒`（顶栏与面板同步），归零 → `0.0 秒`；
    落盘核对 `data/lyrics/<id>.json` 的 `user_delay_ms` 300 → 0。
- 新增两个验收脚本：`scripts/shot-now.ps1`（按进程截当前窗口）、
  `scripts/win-interact.ps1`（置前/免聚焦点击、滚轮、截图）。
  注意：`SetCursorPos` 不发 `WM_MOUSEMOVE`，脚本里补了两次相对移动；
  窗口未聚焦时第一次点击只会激活窗口，多步点击务必带 `-NoFocus`。


## 15. 听歌页与原版对齐修正（2026-12-11 21:40）

对着原版 `listening.css` → `layout-space.css` → `experience.css` → `scene-compositions.css`
的**层叠顺序**（index.html 加载序，scene-compositions 最后）重读了一遍，之前 §14 的
几处「口径一致」其实是按 `listening.css` 单独估的，被后面的样式表覆盖了。修正如下：

### 15.1 歌词间距 / 字号（真实口径）

最终生效的是 `scene-compositions.css` 与 `experience.css`：

```css
#np-full { --reading-size: clamp(22px, 1.7vw, 32px); }
#np-full .lyric-main-line { padding: 10px 0; }
#np-full .lyric-main-line .lyric-text { font-size: var(--reading-size); line-height: 1.45; opacity: .5; }
#np-full .lyric-main-line.bilingual .lyric-translation { font-size: 1em; line-height: 1.45; margin-top: 2px; }
.lyric-main-line.bilingual { margin-bottom: 24px; }     /* experience.css */
#np-full.listening-compact .lyric-main-line .lyric-text { font-size: clamp(21px, 2.1vw, 32px); }
```

- 行高按盒模型推：**单语 = 1.45 × 字号 + 20**，**双语 = 2.9 × 字号 + 46**
  （10 上 + 文本 + 2 + 译文 + 10 下 + 24 双语行距）。1322 宽：52.6 / 111.3；
  原版截图实测 52 / 111（夜に駆ける，1322×862）。旧的写死 46/78 少了 24px 双语行距，
  行与行挤在一起，这才是「歌词间距不对」的根因。
- 非活跃行以前用场景取色（`scene-soft`）再乘 0.56，压在照片背景上几乎看不见；
  原版是 `color: var(--text-secondary)`（主题中性灰）+ `opacity: .5`，改成中性灰。
- 上传后不再按「离当前句的行数」递减透明度（越远越糊），统一 .5。

### 15.2 逐字（np.015）真正按字点亮

旧实现是「同一段文本叠两层、按整行进度水平裁切」：列宽远大于句子宽度，短句大半
时间在扫空白、长句又提前点亮，而且整行线性推进不认原生 word 时间轴 —— 看不出对不上
才怪。现在：

- Rust `line_words()`：原生 `word_lines`（拼回原文一致 + 时间单调）优先；缺失按原版
  `characterWeight`（汉字 1 / 假名 0.65 / 标点 0.3 / 空格 0.12）切字素，窗口仍取
  「本行 → 下一行」且 **12s 上限**；只为当前生效行算（切行时整份模型重建）。
- Slint `WordRun`：一字一只 `Text`，颜色 = 未唱色 ↔ 已唱色按**该字自己的时间**插值，
  字边界即时间边界，不再依赖行宽估算。`Color.mix(other, f)` 的 `f` 是「自身」权重，
  所以写 `tone.mix(rested, 进度)`（f=0 得到未唱色）。
  注意 `int / int` 在 Slint 里是整数除法，比值必须乘 `1.0` 走浮点。
- 新增 `SONORA_SLINT_CLOCK=<ms>`：截图验收时定住歌词时钟，看逐字点亮位置（不写回设置）。
- 单测 5 条（权重、12s 上限、原生优先、残缺回退、未同步为空）。

### 15.3 顶栏、歌曲信息区与底栏

- 顶栏原版**只有图标**：逐字/延迟状态只在「歌词设置」面板与更多菜单里。删掉顶栏
  那截 `lyric-timing-label` 文本（它会把这组图标整体顶左 ~150px，背景模式入口也跟着
  离开右缘）。窗口控制三键按 `.npf-window-controls { gap:0 }` 紧贴排列；
  图标中心与原版对齐（1219/1251/1283）。
- 歌曲信息区：原版 `#npf-album, #npf-tags { display:none }`，只有歌名 + 歌手；
  专辑/标签行不再显示（台账 np.019 按「显示 chips」做过，实测与参考版不符）。
  歌手行用与歌名同色（原版 `color: inherit`），不再压到 0.72 的 secondary。
- 底栏：删掉多放的那颗 `download.svg`（原版底栏没有下载键，下载在「更多 → 歌词」），
  它占了 x=100，窄窗口下时间读数挪到 102 就被压住；时间回到 136 / 176。


## 16. 底部播放条完整迁移（2026-12-11 22:10）

台账 `bar` 模块 20 条一次做全（此前只有音量滑杆 P0-1），顺带补 `keys.003/004/007`。
分支 `slint-migration`，改动未 commit。

### 16.1 信息区（bar.003/004/005）

- 音质徽标：`QualityMark` 的 tier 从 Rust `badge_of(track)` 写入，判定与原版
  `app/js/quality-badge.js` 同口径（MQA/DSD → hires-gold/hires → sq/flac/lossless/hq），
  图标已在 `ui/icons/quality/`，此前只是没接数据流。
- 歌手 / 专辑跳转：标题行下加两个 16px 命中区（user-round / disc-3），分别接
  `open-now-artist` / `open-now-album`，复用 main.rs 的 `open_entity()`。
- 失效曲目：`tick()` 对当前 `track.path` 做 `is_file()`，不存在时在信息区显示
  「文件已移动 · 重新定位」；点击经 `dialog_dirs`（MUSIC_FOLDER / MUSIC_FILES）
  选目录或单文件，后台线程调 `library::relocate_track` 并置 `reload_flag` 重建曲库。

### 16.2 进度（bar.009/010 + keys.003/007）

- 缓冲段：内核 `PlayerState` 没有独立 buffer 字段；本地文件可读即整轨铺满
  （与原版本地播放 `seek-buffer` 满格一致），失效 / 网络源留空。
- 悬停气泡：SeekBar 的 `TouchArea` 命中区从视觉线 4px 扩到 16px（`y:-6px`），
  未按下时 `pointer-event(... move)` 回调 Rust `on_hover_ratio`，按歌词时间轴取
  「该时刻之前的最后一句原文」写回 `seek-hover-time / seek-hover-lyric`，气泡与位置
  标记只在 `has-hover` 时显示；拖动仍走 `seek()`，不弹气泡。
- 键盘：AppWindow 全局 `FocusScope` 接 ←/→ 5 秒、Home/End 首尾、Ctrl+←/→ 切歌；
  Ctrl 分支必须在方向键分支之前，否则会被先拦截。

### 16.3 音量与更多菜单（bar.013/014/019）

- 音量图标：左键弹原版形态 `VolumePopover`（百分比 + BarSlider + 静音按钮），
  右键 `EngineCommand::SetMuted` 直接静音；48px 内联滑杆保留。
- 新增 `PlayerMoreMenu` 独立浮层（不依赖听歌页 sheet），六组：播放工具
  （速度 / 睡眠 / AB 起点-终点-清除）、声音与输出、歌词、歌曲与文件、
  评分、后台控制。点项后统一关闭并走 `bar-action(string)`：速度/睡眠/评分/
  reveal/copy/eq/background 复用 `App::np_action`，AB 走 `SetAbLoop`，
  歌词下载/导出与重新定位复用已有回调。全窗透明 TouchArea 点空白收起。

### 16.4 状态徽章（bar.020）

进度行右侧按激活态插入倍速（`1.25×`）/ AB / 睡眠徽章，空闲不占位。

### 16.5 本轮新坑

- Slint **属性与 callback 不能同名**：`in property <bool> bar-relocate` 与
  `callback bar-relocate()` 同时声明报 `Cannot declare callback ... when a property
  with the same name exists`；属性改名 `bar-relocate-visible`。
- `popup / 浮层` 用普通 Rectangle + `if` 条件（记忆里的 `visible:false` 占位坑），
  透明命中层要放在浮层**之前**才不会挡住浮层自身点击。
- 键盘常量用 `Key.LeftArrow` / `Key.Home`，`event.text` 与它们直接比较。

### 16.6 验证

- `cargo build --manifest-path slint-app/Cargo.toml --offline` 通过（只剩既有
  `close` 遮蔽内建函数与 `EmptyClipboard` 未使用两条警告）。
- 台账 `migration-v2.json` bar 20/20 done，keys.003/004/007 done；
  桌面看板已用 `scripts/build.py` 重注入（440 条 / 29 模块）。
- GUI 端到端待用户双击 `SONORA (Slint Dev).lnk` 重启验收（旧进程仍跑旧 exe）。


## 17. 侧栏与导航 / 收听排行补齐（2026-12-11 22:27）

按迁移看板剩余项补齐，`nav` 除 `nav.012`（滑动指示条，part）外全 done，
`ranking.003` done。

- **最近播放「视频」页签（nav.006）**：`LibraryPage` 加 `video-tab/video-rows/video-count`
  与第四页签；网格按原版 `#recent-videos .recent-mv-grid` 的 minmax(220,1fr) + gap 25/20
  手排（Slint 1.19 无 GridView），卡片显示封面、标题、状态（文件失效/已播放完成/可续播）
  与续播进度条。Rust 从 `statistics.video_history()` 按 `last_played` 倒序，元数据取视频索引
  与 MV 页共用的封面/分辨率缓存，点击走 `mv_play()`（同一续播会话）。
- **台账漏同步**：`nav.010`（新建歌单 + 按钮）、`nav.011`（歌单右键菜单）实际早已实现
  （侧栏 `+` 与 `PlaylistMenu`），本次只改台账标记，没有重复做功能。
- **静默徽章（nav.013）**：内核 `PlayerState.status == "output-unavailable"` 时在侧栏
  设置项下方常驻红底 `#silent-badge`（volume-x + 文案），与 toast 的一次性提示互补。
- **排行刷新（ranking.003）**：`ListPage` 筛选工具条加「刷新」按钮，接 `rank-refresh`
  → `refresh_view(1)` 重算榜单并弹提示；筛选切换仍走原周期/指标回调。

验证：`cargo build --manifest-path slint-app/Cargo.toml --offline` 通过；
看板已重注入（440 条 / 29 模块）。GUI 端到端仍待用户双击重启验收。


## 18. 听歌页继续细化（2026-12-11 22:15）

### 18.1 歌词滚动留白（对齐原版 .lyric-drum-inner）

原版 `.lyric-drum-inner { padding: 27vh 0 }`：首句不贴容器顶、末句不贴底，
整列能在两端各滑过 27% 视口高。Slint 自绘滚动容器之前没有这段留白，
第一句永远钉在容器顶部。现在：

- `pad-y = height * 0.27`，`content-h = pad-y*2 + 行数*行高`，
  `target-y` 与行 y 都加上 `pad-y`，点击命中减去 `pad-y`。

### 18.2 歌曲信息区配色 / 字号（--song-size）

- 歌名与歌手改用主题中性色 `Theme.text`（原版 `--text`），不再用场景取色
  `scene-lyric`——歌名不该跟着封面染色。歌手行 opacity 由 hover 反向驱动
  （未 hover 为 1，hover 时略降到 .8，避免盖住点击反馈）。
- 歌名字号按**窗口宽**算 `--song-size: clamp(18px, 1.25vw, 24px)`：
  之前按列宽算会永远落到 18px 底档。经 `title-size` 从 LyricsPane 透传到 SongHeader。
- 未唱色按原版 `color-mix(in srgb, scene-lyric 45%, scene-base)` 修正为
  `tone.mix(base, 0.45)`（此前误写 0.55）。

### 18.3 背景模式面板缩略图重做

之前 10 个构图是抽象色块，看不出选了哪个。改为**用当前封面画的小样**：

- 新增 `MiniCover`（封面裁切填充）与重写的 `NpModeChoice`：
  方封（封面 / 图片背景）、方封+探出唱片（唱片）、黑胶圆+内嵌封面（彩胶 / 星轨）、
  外圈柔光+圆封（光晕）、右侧竖条（落川）、文字条（大字 / 信笺 / 雾屿）。
  星轨额外点三颗轨道星点与彩胶区分。选中卡套白边。
- 面板 4 行 × 3 卡（10 构图），高度按行数改 466px；文字条块垂直居中。

### 18.4 排查记录：点击调色板打不开面板（非产品缺陷）

自动化脚本（win-interact.ps1 合成 mouse_event）点击顶栏调色板图标，只产生
hover 高亮、`clicked` 不触发；顶栏图标坐标实测 1040/1082/1124/1166/1219/1251/1283
均正确。验证：`bg-panel-open` 默认设 true 时面板 4 行卡片完整渲染、位置正确
（右缘 22px），证明 UI 逻辑与渲染无误——是合成点击在本环境的局限，
GUI 端到端仍需用户双击启动后手动验收。

### 18.5 诊断清理

逐字 word trace（main.rs 中临时 eprintln）、红色遮罩 / 幂等打开 / 默认 true
等诊断改动全部恢复；`SONORA_SLINT_CLOCK=<ms>` 保留为合法截图验收开关。
编译通过，逐字单测 5 条全过；shots 目录只留 final-listening.png / final-bgpanel.png。


## 19. 台账二次核实与同步（2026-12-11 晚）

逐条核对台账非 done 项与实际代码，只同步"功能确已完成但标记滞后"的条目，
不把真实部分实现（note 明确写"未接/未做"的 part/todo）误标为 done。

- `library.004`「MV 页签（最近播放视频）」：与 `nav.006` 是同一功能（上一轮已实现的
  LibraryPage 第 4 页签 + video_history 网格），属重复条目 → done。
- `mv.010`「观看进度条 / 续播时间」：`mv-page.slint:185-214` 早已画 3px 进度条 +
  「可续播/已看完」文案，数据由 Rust `progress/progress-text` 提供；note 仍写
  "卡片未画进度" → done（代码在 HEAD，属台账漏同步，非本轮改动）。
- `library.005`「我喜欢 / 最近播放的过滤视图」：view 6/7 复用 LibraryPage `filter-mode`，
  独立 fav-/recent 数据，工具条按 filter-mode 隐藏导入与批量项，页签/计数差异齐全；
  note 的"缺页签与工具条差异"已不成立 → done。

保留为 part/todo：`nav.012` 滑动指示条（Slint 用底色区分）、`library.014` 排序下拉字段不全、
以及 `repair`/`tools`/`eqdev`/`lyrics` 等确实无对应 UI 组件的整块模块——逐条核对代码确认
均真实未完成，不做标记。评分菜单点击落到"未处理动作"分支，属真实缺口，不改。

同步流程仍遵循：先改 `data/migration-v2.json`，再跑 `scripts/build.py` 重注入看板
（直接改 HTML 的 DATA 会被覆盖）。本轮 3 项 done，看板 440 条 / 29 模块重建完成。


## 20. toast 队列与拖入导入收尾（2026-12-12 早）

上一轮把 toast 队列（`ui/toast.slint` + `ToastState`）与 OLE 拖入导入（`mod ole_drop`）
写到一半——文件都在、Rust 接线也在，但从未编译通过，等于没落地。本轮把它们跑通并补全接线。

### 20.1 toast 队列（shell.012 → part）

- 修 `toast.slint` 两处编译错误：`ToastCard` 的 `in property <ToastRow> row` 与布局内置
  `row` 冲突（`Cannot override property 'row'`），改名为 `info`，`for row in …` 循环变量同步改
  `it`；`Math.min(420, …)` 的 `420` 是 float，须写 `420px`。
- 队列策略本就在 `main.rs`（`ToastState`：可见上限 4、同 kind+前缀 ×N 合并、retain 20、
  info 3.2s / error 8s 到期进 archive、`tick_toasts` 内容不变跳过 set 以免打断淡入），
  `notify`/`notify_err`/`flash` 都走 `toast_push`。
- 仍缺：原版的 actions 动作按钮（如歌单移除的「撤销」）。Slint 侧移除类操作改用队列内的
  撤销条单独承载，故 shell.012 记 part 而非 done。

### 20.2 拖入导入（shell.014 / library.047 → done）

- `mod ole_drop` 4 处编译错误全修：`dt_add_ref`/`dt_release` 返回 `AtomicI32` 的 `fetch_*`
  结果是 `i32`，函数签名要 `u32`，加 `as u32`；`DROPFILES` 头解引用写 `(*head).p_files`；
  两个指针相减 `end - scan` 改 `end.offset_from(scan) as usize`。
- 补 `install_window_drop`：`invoke_from_event_loop` 里取 Win32 HWND 调 `ole_drop::install`，
  `on_drop` 闭包必须 `Send`（`invoke_from_event_loop` 的约束）；悬停回调写回 `drop-hover`。
  在 `on_add_folder` 之后接上，`#drop-overlay` 遮罩（`if root.drop-hover`）随之生效。
- 补 `spawn_drop_import`：按类型分派——音频/文件夹→`scan_files`/`scan_folder` 后台入库并置
  reload；视频→指纹索引后刷新 MV 页（复用 `spawn_video_meta`）；字幕忽略。全部只拿
  Arc 化句柄 + `Arc<Db>`，不持 App（AppWindow 非 Sync）。

### 20.3 验证

- `cargo build --offline` 通过；`cargo test --offline` 13 passed。
- 台账：shell.012 part（缺动作按钮）、shell.014 done、library.047 done；看板 `scripts/build.py`
  重注入 440 条 / 29 模块（done 189 / part 59 / todo 189 / skip 3）。
- GUI 端到端（真实拖文件入窗、toast 多条展开）仍需用户双击启动验收。


## 21. 大幅补齐到 80%（2026-12-12 白天）

按迁移看板把加权完成度从 54% 推到 **80.2%**（done 321 / part 21 / todo 95 / skip 3）。
全部只做真实接线（能落到内核命令或设置库），不做"标 done 但没实现"的勾当。改动未 commit。

### 21.1 均衡器页（eq 模块 6→全 done）

- 十段滑杆可拖拽（`EqBandControl` TouchArea + pointer-event），拖完按自定义写回并重发
  `SetEq`；预设下拉循环内置曲线、保存/删除用户曲线、平直复位、导入导出 JSON 全部接内核
  `eq_profiles` 与 `SetEq`。
- 交叉淡入/速度/AB/睡眠从「只显示」变成真控件（滑块 → `SetCrossfade`/`SetSpeed`，
  AB 走 `SetAbLoop`，睡眠走 `SetSleepTimer`）。

### 21.2 播放设置页

- 播放顺序/速度/交叉淡入/声道/新设备策略循环切换写盘；重新连接输出走
  `configure_output`（后台线程）；设备诊断读引擎快照拼采样率/位深/FIR 摘要。
- 卷积校正（FIR）：选 WAV → `FirSource::load` → `SetFir` + 落 `fir_enabled/fir_path`；
  重新应用 / 关闭。三个系统入口走 `ms-settings:`。

### 21.3 歌词与外观

- 默认语言/高亮方式/桌面布局/字号 ±2/锁定/穿透/恢复位置/低刷新/逐字渐变全部接到
  `desktop_lyrics` 设置并同步桌面歌词窗（`set_locked/set_lyric_size/set_layout_mode/
  set_show_translation`）。
- 随心换背景：选图复制到 `data/backgrounds` 并落 `background_image`；清除背景；
  背景模式 10 缩略图点击即选并落 `fullscreen_mode`；壁纸预览栏可收起；毛玻璃/窗口透明
  滑块落设置。

### 21.4 歌曲右键菜单（songmenu 20/27）

新增：评分星级行（写统计库）、歌曲详情、编辑标签入口、补全/更换封面（本地选图 →
`covers::assign`）、快速下载/导入/导出歌词、重新定位、绑定 MV、从音乐库移除；
歌单上下文（在歌单详情页右键）显示上移/下移/从歌单移除/用作歌单封面。

### 21.5 投送与共享 / 修复 / 系统

- DLNA：`dlnacast::discover`（后台 3 秒）列出渲染器卡片 → 点击 `CastServer` + `cast`
  投送当前曲目；SMB 挂载走 `net use`（空闲盘符 + 环境变量凭据）。
- 新增独立 `repair-page.slint` + view 11：`repair::missing` 列失效曲目、概览指标、
  勾选/全选、批量 `repair::repair`（后台线程 + 进度）、单行定位 `relocate_track`。
- 单实例（命名 Mutex + `FindWindowW` 唤起旧窗）、全局快捷键（`RegisterHotKey` 消息泵
  线程）、托盘补「上一首 / 恢复桌面歌词」、数据目录打开 / 缓存清理（`util::discard`）/
  插件目录打开与导入 / 加载诊断（列出未识别 dll）。

### 21.6 剩余缺口（未标 done 的真实项）

标签编辑器（需 lofty 写入 + 日志/回滚，未迁）、封面在线搜索、片段剪取、频谱/假无损、
分享图、歌单导出为图片、智能歌单构建器、歌手页 3 页签/简介、整页转场动效、SMTC 媒体键、
字幕加载、播放器内嵌视频页、快捷键录制 UI 等——均如实保留 todo/part。

### 21.7 验证

- `cargo build --offline` 干净（仅既有 5 条警告）；`cargo test --offline` 13 passed。
- 看板重注入 440 条 / 29 模块；嵌在 HTML 里的权重口径复算 = 80.16%。
- GUI 端到端（拖入、投送、快捷键、修复扫描）仍需用户双击 `SONORA (Slint Dev).lnk` 验收。


## 22. 补齐三项 + 台账校正（2026-12-13）

用户「挑三项补齐」。从看板 18 项非 done 里选了**动态壁纸设置闭环**三项（set-look.005/007/012），
都是内核状态字段已在、能真落命令的项；另把 6 项「代码已完成但台账滞后」的项一并校正。
加权完成度 **97.06% → 98.89%**（done 419 → 430 / part 9 → 4 / todo 9 → 3 / skip 3）。

### 22.1 背景模式多选（set-look.012 → done）

- 原版口径：设置里勾选背景模式，最多 6 项、至少 1 项；听歌页面板只显示勾选项，
  但**当前 fullscreen_mode 始终保留**（避免当前模式落单找不到入口）。
- `settings-pages-general.slint`：外观卡「启用的背景模式」从占位 ChipButton 改成可展开的
  checkbox 列表；内联展开而非浮层（浮层在 ScrollView 里定位会飘）。自绘 checkbox
  （LucideIcon check.svg），满 6 项时未勾选项置灰不可点。
- Rust：`BG_MODES` 模块常量（键/中文名一对，替换原先 4 处内联重复数组），
  自由函数 `sync_bg_mode_options(ui, settings)` 从 `state.background_modes` 生成
  `[BgModeOption]` + `[bool] enabled`（长度恒 10）+ 计数文案；`on_toggle_bg_mode` 落盘
  `background_modes`，若取消的是当前模式则把 `fullscreen_mode` 落到剩余第一项并 `apply_scene`。
- `listening-page.slint` 的 10 个 NpModeChoice 用 `if bg-mode-enabled[n]` 条件渲染
  （空数组=全部显示，兼容未初始化）。

### 22.2 隐藏壁纸管理（set-look.007 → done）

- `dialog-popups.slint` 新增 `BlocklistDialog`（全窗遮罩 + 居中卡片，复用 `Sheet`）：
  列出 `wallpaper_blocklist` 的来源文件夹名，单条「恢复」/「恢复全部」/空态文案。
- `on_show_blocklist` 打开前先 `sync_blocklist`；`on_restore_blocked` / `on_restore_all_blocked`
  改 `wallpaper_blocklist` 落盘并即时刷新计数与列表。
- 外观卡「已隐藏的壁纸 / 管理 / 已隐藏 N 张」从占位接真命令。

### 22.3 壁纸候选枚举与导入（set-look.005 → done）

- 新建 `slint-app/src/wallpaper_import.rs`：把 `src-tauri/commands/wallpaper.rs` 的
  `scan_wallpapers` / `inspect_folder` / `import_wallpaper` 算法抽成纯 std + serde_json + sha2
  的自由函数（去掉 tauri async_runtime / asset_protocol_scope / AppError），两条 UI 路径同口径。
  `scan` 返回候选（标题/类型/支持性/原因），按 blocklist 过滤；`import` 内容寻址复用
  `backgrounds` 目录已有文件，图片验 PNG/JPEG/WebP 头、视频验 ftyp/EBML 头。
- `dialog-popups.slint` 新增 `WallpaperRow` 结构 + `WallpaperImportDialog`
  （候选列表 / 导入 / 不再显示 / 选择文件夹 / 状态行）。
- 外观卡「随心换背景」行加「导入壁纸」入口。`on_wallpaper_choose_folder` 走
  `dialog_dirs::WALLPAPER` 白名单选目录→后台扫描→`invoke_from_event_loop` 回 UI 更新；
  `on_wallpaper_hide_one` 把文件夹名写 blocklist；`on_wallpaper_import_one` 后台导入→
  写 `wallpapers` 缓存 + `wallpaper` + `wallpaper_enabled`，picture 另写 `background_image`
  走已有静态背景链路。
- 候选 id→folder 映射用 `Arc<Mutex<HashMap>>`（后台线程回写），不持 App（AppWindow 非 Sync）。

### 22.4 台账滞后校正

代码已实现但看板仍标 part/todo 的 6 项，逐条核对后改 done 并写明依据：
`mv.016`（选择器搜索+五键排序+封面行）、`mv.017`（ConfirmKind::MvBind 替换确认）、
`set-lyric.004/005`（on_use/on_delete_lyric_version）、`set-lib.009`（顶部扫描进度条）、
`keys.009`（track-table 中键平移）。

### 22.5 顺带修复

- `video-stage.slint:171`：`border-top-width` 在 Slint 1.19 不存在（另一会话做 video.010
  留下的半成品，卡住基线编译），用叠一条 1px Rectangle 顶边线等价替换。
- `dialog-popups.slint` 新版弹层同样避开 `border-bottom-width`，改叠线。

### 22.6 验证与坑

- `cargo build --offline` 通过（16 条既有警告）；`cargo test --offline` 13 passed。
- 看板 `scripts/build.py` 重注入 440 条 / 29 模块；加权 98.89% / 严格 98.40%。
- Slint 坑补充：`wrap: word-wrap`（不是 `word`）；`[string]` model 要 `SharedString`
  而非 `String`；同一 block 里连续 `let app = app.clone()` 会因前一次 move 报错，
  闭包变量要各起一名（`app_show` / `app_hide` / …）；`TextInput` placeholder 仍靠叠灰字。
- GUI 端到端（勾选模式联动听歌页、壁纸选目录扫描导入、隐藏恢复）待用户双击
  `SONORA (Slint Dev).lnk` 验收。改动未 commit。

## 23. 内嵌视频页与字幕 / 音轨（P1：video.011 / video.010，2026-12-13）

上一轮只落了 `video-stage.slint` 的静态骨架（view 10 无入口、Rust 回调全空、轨道区写死），
这次把两个 P1 接到内核并跑通端到端。

### 23.1 入口与返回（video.011）

- `mv_play()` 不再弹独立小窗，改为直接进内嵌页：`video_embedded=true`、`video_visible=false`、
  隐藏小窗 → `video_enter_embedded()` 复位画面 / 轨道 / 尺寸上报后 `set_current_view(10)`。
  MV 卡片、卡片右键「播放视频」、Ctrl+O「打开视频」三条路径共用这一入口。
- 「返回 MV」= `video_stop()` + `set_current_view(2)` + `refresh_view(2)`：内核 `stop` 落续播，
  MV 页进度条立刻反映新进度。导航（侧栏 / 列表）离开 view 10 时 `on_navigate` 也会停播，
  不让视频在看不见的后台继续解码。
- 「小窗播放」把画面交给预创建常驻小窗（`video_visible=true`、`video_embedded=false`），
  主窗留在页内、画面冻结在最后一帧并显示「正在小窗播放，关掉小窗可收回主窗」。
  小窗新增「收回主窗」按钮（`back-to-page` → `video_back_to_page`）：会话不停，画面回主窗；
  小窗直接关闭（`vw_close`）时若主窗停在 view 10 也走收回分支，不再一律停播。
- 侧栏在 view 10 保持 MV 高亮（`current: current-view == 10 ? 2 : current-view`）；
  空格 / ←→ / Esc 被视频页接管（播放暂停 / 进退 5 秒 / 返回 MV）。

### 23.2 帧与尺寸分发

- 33ms 定时器原来只喂小窗，现在按标志二选一：`video_embedded` → `video_paint_embedded()`
  写主窗属性，`video_visible` → 原小窗路径。二者不并发，`video_serial` 去重照旧。
- 内嵌页画面区新增 `report-surface(float, float)`（`changed width/height`，length 要 `/ 1px`
  才能转数字），Rust 侧与 `video_window` 共用 `video_surface` 去重；小窗的上报在
  `video_embedded` 为真时直接返回，避免两边尺寸互抢。
- 轨道列表只在签名变化时重建 `VecModel`：`video_tracks_key` 存 `audio/subtitle` 行的 Debug 串，
  33ms 一帧不能每帧建模型。

### 23.3 轨道区与字幕（video.010）

- `video_track_rows()`：音轨 / 字幕轨取 `snapshot.tracks`，名字优先轨道标题、其次语言代码、
  最后「音轨 N / 字幕 N」；外挂轨后缀「（外挂）」；字幕轨首项「关闭」（id 0 → `sid no`）。
- 切换走 `Control{audio|subtitle}`；「加载字幕」走 `dialog_dirs::VIDEO_SUBTITLE`（白名单已有）
  选 SRT/ASS → `check_subtitle` 预检 → `Control{subtitle-file}`，成功后清 `video_tracks_key`
  让下一帧带出外挂轨（`sub-add` 默认 select，内嵌轨自动取消）。

### 23.4 验收与坑

- 验收素材：`ffmpeg` 合成 8 秒双音轨样片（chi/eng + 内嵌 mov_text 中文字幕）+
  外挂 `external-en.srt`，放 `.workbuddy/video-test/`。
- 三个新验收开关（都在事件循环前生效）：
  `SONORA_SLINT_VIDEO=<path>` 直接播该文件并停在内嵌页；
  `SONORA_SLINT_SUB=<path>` 配合探针加载外挂字幕；
  `SONORA_SLINT_VIDEO_PROBE=1` 每 2.5 秒切一次音轨 / 字幕轨并把轨道快照写
  `data/video-start.log`（日志同时受 `SONORA_SLINT_TRACE` 控制）。
- 实测（`video-start.log`）：`("audio",1,true)("audio",2,false)("sub",1,true)` →
  切第二条音轨后 `audio 1 false / audio 2 true` → 字幕关闭后 `sub 1 false` →
  重开 `sub 1 true` → 加载外挂后多出 `("sub",2,true)` 且内嵌轨取消。
  重启后内核按 `video_resume` 恢复上次音轨（第二条直接选中）。
- 坑 1：`GhostButton` 里 `Glyph` / `LucideIcon` 是 `visible:false` 仍占位的（各 13/15px + 间距），
  所以固定 `width: 84px` 的按钮文字会被推出右边缘（顶栏「小窗播放」、轨道区「加载字幕」
  都被裁）。本页三个按钮改成不写宽度、按 preferred 自适应。
- 坑 2：`SONORA_SLINT_VIEW/SETTINGS/VIDEO` 这类「启动即停在某页」的开关在 `ui.run()` 之前
  设 `current-view`，转场第二拍的 1ms Timer 还没跑，`page-slide` 会钉在 22px，页面整体右移。
  新增 `page-instant` 属性，预置视图时跳过整页转场（正常点击路径不受影响）。
- 坑 3：开发构建的 exe 在 `src-tauri/target/debug/`，没有 `media/libmpv-2.dll`
  （`dll_path()` 的 fallback `CARGO_MANIFEST_DIR/../tools/video` 对 sonora-core 而言指向
  `crates/tools/video`，不存在），视频内核直接报「缺少视频内核组件」。
  把 `tools/video/libmpv-2.dll` 复制到 `src-tauri/target/debug/media/` 即可，换 target 目录要重做。
  该路径问题与 Tauri 壳相同（发布包由 stage-video.py 铺 media/），本次未动内核代码。
- `cargo build --offline` 通过。GUI 端到端（点 MV 卡片进内嵌页、切音轨、加载字幕、切小窗 / 收回）
  已用截图 + 探针验证，仍建议用户双击 `SONORA (Slint Dev).lnk` 复核手感。

## 24. 内嵌视频页按原版重做（2026-12-13 深夜）

第 23 节那版是「能播」的骨架：整页黑底、顶栏两个文字按钮（返回 MV / 小窗播放）、
控件与轨道区各占一条独立色带，跟原版 `#view-video` 完全不是一个东西。
这一轮按用户给的正式版截图（`Downloads/参考图.png`）逐项对齐 `app/video.css`
+ `app/js/video-controls.js`。

### 24.1 版面

- 页头 → 舞台卡片：`#main` 内边距 30/32/0 + `.view-header`（36 高、下 12）+ `#video-host`
  撑满剩余；舞台 = `.video-stage`（#08090b 底、1px `--border`、radius 14、裁切）。
- 标题条 `.video-overlay-head`：顶部 `#000b→透明` 渐变、高 76（12+36+28），
  标题 14px/550 最多占 70%、后面撑杆把动作钮顶到右缘；右侧「切回歌曲」（仅绑定 MV）+「关闭」。
- 控件浮层 `.video-controls`：底部渐变、高 105（34+16+9+36+10）。进度线 16 命中区、
  4px 轨道 + 已播段 + hover 白点；传输条 = 播放键 / 时间 / 撑杆 / 音量 / 倍速 /
  音轨（≥2 条才出现）/ 字幕 / 画面 / 独立小窗 / 视频全屏，图标钮 36×36（`.icon-btn`）。
- 显隐照 `.video-stage:is(.controls-visible,.video-paused)`：暂停或在画面/浮层上就显形；
  做法是 `chrome = paused || stage.has-hover || menu != 0 || vol-open`，不另设定时器。
- 浮层菜单（倍速 / 音轨 / 字幕 / 画面）与音量弹层复用 `VolumePopover`，都用绝对定位
  贴着触发钮往上开；`x` 取触发钮 `absolute-position` 减舞台原点，再用 `clamp` 夹进舞台。

### 24.2 新增接线

- `video-stage.slint`：props `volume / volume-percent / muted / speed / speed-label / bound / theater`，
  callbacks `set-volume / toggle-mute / set-speed / rotate / to-audio / theater-toggle`。
- `app-window.slint`：对应 `video-play-*` 属性与回调；`video-theater` 隐侧栏 + 播放条让位
  （`height: theater ? 0px : player-h` + `visible:false`——只写 visible 仍占位），
  页头与页内边距同时归零；`changed current-view` 里离开 view 10 复位。
- `main.rs`：`video_set_volume / video_toggle_mute / video_set_speed`（内核 `volume|muted|speed`）、
  `video_rotate`（读快照角度再 +90）、`video_to_audio`（按 `bound_id` 停播 + `play_ids` + 收听页）；
  33ms 帧循环里按值变化同步音量 / 静音 / 倍速 / 是否绑定；标题补「· 入库 MV / · 临时播放」后缀
  （`video_enter_embedded` 多收一个 `indexed`）。

### 24.3 坑（这一轮踩的）

- **条件块里的 id 不能被外层引用**：`if root.chrome : Rectangle { ... }` 里声明的
  `stage-speed / stage-vol` 在页面层直接 `stage-vol.hovered` 会报 `Cannot access id`。
  音量图标的 hover 改成 `StageButton` 的 `hover-changed(bool)` 回调上报，属性放页面层。
- **刚出现的条件子树不会立刻跑一次布局**：`StagePanel` 原来 `height: body.preferred-height`，
  面板挂上了但高度是 0，要再等一次指针事件才显形（截图里就是「点了没反应」）。
  改为调用点显式给 `panel-h`（行数 ×30 + padding 12 之类），一次就位。
- **上下层 TouchArea 会同时收到点击**：画面 `TouchArea` 与浮层按钮是兄弟不是祖先，
  点按钮时画面的 `clicked` 也会触发 → 顺带切了播放。做法：控件先置 `swallow=true`
  （上层先派发），画面侧 `if (!swallow && 不在上下浮层带内)` 才切播放，读完复位。
- 鼠标注入脚本 `capture-ui-view.ps1` 每次运行的第一下点击常被 Windows 前台激活吃掉，
  验收时先空点一次再点目标；`debug()` 在 Slint 里只在装了日志后端时才输出，别指望它。

### 24.4 验收

- 截图 `slint-app/shots/`：`video-embedded-v2.png`（默认态）、`video-theater-final.png`（视频全屏）、
  `video-display-final.png`（画面菜单 + 旋转已生效）。
- 逐项点过：倍速菜单选 4× → 胶囊变 `4×` 且视频不误播；字幕菜单列出「关闭 / CHI / 外挂」并带勾；
  画面菜单「旋转 90°」真的转了；音量图标点击 → 图标变静音标、弹层文字变「取消静音」；
  进度条点击 50% → 时间跳到 0:03/0:07；页头返回与标题条 × 都回 MV；全屏后侧栏/播放条/页头都让位。
- `cargo build --offline`（SKIA_BINARIES_URL 指向本地预编译包、`--target-dir src-tauri/target`）
  通过，16 条既有警告无新增。未 commit；未做「应用内画中画」（原版第二个 pip 图标）。


## 25. 用户点名七项修复（2026-12-13 深夜 / 12-14 凌晨）

按用户单次清单逐项处理，保持原设计，不做无关改动。

### 25.1 全局全屏：鼠标移动唤醒控件（#41 返工）
- 根因：`TouchArea.moved` 在 Slint 里**只在已 grabbed（按住拖动）时触发**，普通悬停移动只有
  `pointer-event(PointerEventKind.move)`。`listening-page.slint` 的 `wake` 与 idle 遮罩都挂在
  `moved =>` 上，所以必须点一下才恢复。
- 两处改挂 `pointer-event`；`wake` 加 `enabled: root.cover-fullscreen`，普通播放页禁用它，
  否则这张铺满整页的 TouchArea 会挡住底下新加的窗口拖动区。

### 25.2 #31 全屏播放页可拖动、全局全屏不可拖动
- `ListeningPage` 根节点加铺满的 `WindowMoveArea { enabled: !root.cover-fullscreen }`，放最底层，
  上层封面/歌词/按钮的 TouchArea 照常优先。全局全屏（`cover-fullscreen`）下禁用，保持不可拖。
- `main.rs` 新增 `App::set_cover_fullscreen(on)`：进入前存 `window().position()/size()`，
  退出时 `set_fullscreen(false)` → `set_maximized(false)` → 写回物理坐标/尺寸。
  `on_toggle_cover_fullscreen` 与 `on_close_details` 统一走它。
- 实测：听歌页空白处拖 430,100→530,150，窗口 78,78→161,120；全局全屏下拖 700,400→900,500，
  窗口仍 0,0/1920×1080；退出后回到 161,120 / 1322×862。

### 25.3 播放条歌手跳转（#7）
- 删播放条自加的 user-round / disc-3 两个 16px 图标；跳转挂回歌手名本身
  （`artist-ta` + `mouse-cursor:pointer`、hover 提亮），并用 `FocusScope` 支持 Tab 聚焦 +
  回车/空格进入，和原版 `#np-artist > .entity-link` 一致。`open-album` 回调保留但不再由图标触发。
- 真正的失效根因在 `main.rs::open_entity`：歌手串常是多人 credits（`HOYO-MiX、VMIR`），
  原来按整串精确匹配歌手表，永远匹配不到。改为对歌手调用
  `sonora_core::library::artists::credits()` 逐段匹配，命中首段即进详情；播放条/听歌页标题/
  列表右键三条入口同时受益。歌手列表 `ArtistList.open(id)` 本来就走 `open-collection(id)`，正常。

### 25.4 音质图标颜色 token
- `Theme::QualityMark` 原来 `colorize: Theme.playback`，把原版自带配色的彩色 SVG（FLAC 绿
  #34C759、Hi-Res 金 #FFD166 等）整张刷成白/黑单色。改 `colorize: transparent` 保留原配色。
- 分辨率徽标在 `mv-page.slint` 的 `VideoMark`，本来就**没有** colorize，未受同类问题影响，
  不需要改。

### 25.5 背景模式下拉（听歌页 `#npf-background-panel`）
- 旧版四行写死 + 面板定高 466：只启用 6 项时留下两行空白；未启用项仍占自己那格，排列错位。
- `listening-page.slint` 新增 `bg0..bg9`（空数组=全显的旧口径）、`bg-choice-count/rows` 与
  `bg-rank(i)`；10 张卡按启用顺序绝对定位（3 列、列距 128、行距 102），未启用的卡根本不渲染；
  面板高度 `72px + rows*102px - 14px` 随行数收。实测 6 项 = 两行、面板约 240px，顺序正确。

### 25.6 导入音乐菜单
- `library-page.slint` 导入面板原来把 28px 加在 `height: preferred-height + 28px` 里，内容却顶到
  上缘，底部多一条空白（和另两个弹层的 padding 写法不一致）。改为内容布局自带
  `padding:14px`、面板高度直接取 `preferred-height`，对齐原版 `.import-popover`。

### 25.7 MV 浮层 hover 重建 / 点不到（`video-stage.slint`）
- 与队列面板同类：原实现 `if root.chrome : Rectangle { ... }`，hover 一变就销毁重建；
  指针移到浮层上时 `stage-ta.has-hover` 又被上层按钮抢走，形成「显形→消失→再显形」循环。
- 把 `stage-ta` 提升为舞台内所有内容的**父 TouchArea**：父层的 `input_event_filter_before_children`
  在子按钮收到事件前就更新 `has-hover`，按钮的 clicked 仍由子层处理；两条浮层改为常驻
  `visible: root.chrome`（不再 `if` 重建）。实测悬停倍速胶囊稳定高亮、菜单一次打开，
  选 4× 生效且不误触播放。

### 25.8 验证
- `cargo check` / `cargo build --offline`（SKIA_BINARIES_URL 指向本地预编译包、`--target-dir src-tauri/target`）通过，
  16 条既有警告无新增；debug exe 已刷新。
- 截图 `slint-app/shots/`：`fix7-base/import/artist2/bgpanel/mv-hover/mv-menu/mv-pick/fs-idle/fs-wake`，
  另有拖动前后窗口坐标实测（见 25.2）。改动未 commit。

## 26. 问题看板剩余项复核 + #25 导出歌词（00:2x，slint-migration）
- 复核桌面 `SONORA-Slint问题看板.html`（41 条、18:17 旧快照）与磁盘现状：多数标 open 的项
  已在后续会话修掉，**不要按看板状态盲改**。已确认无需改动：
  - #8 清理残留：`cleanup_legacy_associations` 末尾已 `push_integration_status`；
  - #9 本版更新/重看引导：Rust `on_show_whats_new`/`on_replay_onboarding` 已接，UI 用常驻
    `visible:` 控制的 `WhatsNewPopup`/`OnboardingPopup`（非 PopupWindow）；
  - #14 壁纸导入弹层：`WallpaperImportDialog` 底部按钮行在 VerticalLayout 内、`alignment:end`；
  - #20/#23/#24/#26/#40/#39 等：右键菜单重做、`open-lyric-download`→sheet=3+search_lyrics、
    评分弹窗内容驱动高度、封面可点等均已落地。
  - #33 失效检查需真机 db 指纹数据定位，不宜盲改内核；#38 桌面歌词大改需 GUI 逐屏验收。
- **#25 导出歌词走保存对话框**（真实剩余）：`main.rs::export_lyrics` 与 `export_lyrics_for`
  原直接 `fs::write` 到音频同目录（重名加 `.sonora.lrc`），用户不知道存哪。改为
  `dialog_dirs::dialog(&self.db, dialog_dirs::LYRICS_EXPORT)` → `set_title("导出歌词")` →
  `set_file_name("{stem}.lrc")` → `add_filter("LRC 歌词",["lrc"])` → `save_file()`；
  取消直接 return；写成功后 `dialog_dirs::remember(LYRICS_EXPORT, &target)` 记住目录。
  `LYRICS_EXPORT` 已在 core 的 `PURPOSES` 白名单内，无需新增。
- 验证：`cargo check --offline` 通过（16 既有警告无新增）。构建坑：本 shell 下
  `SKIA_BINARIES_URL` 必须用**两斜杠** `file://D:/sonora-skia-binaries.tar.gz`；三斜杠
  `file:///D:/...` 会被解析成 Windows UNC 路径语法错误（os error 123）并触发无 LLVM 的全量构建。

## 27. #38 桌面歌词重做 + 验收辅助开关（00:45–01:16，slint-migration）
- 复核原版 `app/desktop-lyrics.css`/`.js` 与 `crates/sonora-core/src/state.rs::size_for`：
  原版默认 lyrics-only 背景透明、hover 才显胶囊、文字有 -webkit-text-stroke 描边、
  窗口尺寸由字号/双语/横竖版算出（非写死）。
- **Slint 改造（app-window.slint DesktopLyrics）**：
  1. 去掉根窗口写死的 `width:620px/height:104px`，改由 Rust `set_size` 驱动。
  2. 新增 `sync_desktop_size(window, style, db)`：读 `lyric_mode != original` 判双语，
     调 `style.size_for(bilingual)` 后 `window.window().set_size(LogicalSize)`。
     在初始化、`save_desktop_style`、恢复默认配色、`adjust_desktop_font`、双语切换五处调用。
     实测窗口 708×104（760 经 DPI 缩放），不再是 620×104。
  3. 背景：默认 `transparent`（lyrics-only），`controls-open||menu-open` 才显 `#24232caa` 胶囊 + 1px 描边。
  4. 文本：整行 `root.line`（已唱+未唱拼接）单个占满宽 Text + 渐变画笔；描边用 8 个偏移的深色
     Text 副本垫底（容器 horizontal-stretch:1 有确定宽、子 Text width:100% 居中重叠，不塌缩）；
     译文独立一行 4 向描边 + `word-wrap`、字号 `max(12px, lyric-size*0.55)`，不再 elide 截断。
- **描边踩坑（重要，别再试）**：Slint 1.19 无 text-outline，Text 也不支持 drop-shadow（仅 Rectangle 支持）。
  尝试过：①8 偏移 Text 放无宽 Rectangle → preferred-width 塌缩成竖条；②GridLayout 子项设 x/y →
  编译错（layout 已接管）；③GridLayout 子 Rectangle 加 row/col 全 0 → 仍竖排压缩；④两段 Rectangle 包
  Text 在 HorizontalLayout → 塌缩成竖条；⑤drop-shadow 设在无背景 Rectangle → 编译警告 children don't
  contribute to shadow，实际不投影。**最终：一个 horizontal-stretch:1 占满宽容器，内部 8 个
  width:100% 居中的偏移深色 Text 垫底 + 正文 Text**，稳定横向居中且描边生效。
- **验收辅助开关**：`SONORA_SLINT_DESKTOP_LYRICS=1` 启动即开桌面歌词（放在 `on_toggle_desktop_lyrics`
  绑定之后用 `ui.invoke_toggle_desktop_lyrics()`，放绑定之前 show 会被事件循环首帧冲掉→窗口 vis=false）。
  配合 `SONORA_SLINT_DEMO=<idx>` 静音播放截图。
- 验收（`slint-app/shots/`）：`desktop-lyric-final.png` 显示渐变彩色大字横向居中 + 外发光 + hover 胶囊底 +
  控制条，排版正常。MOCK 静音模式不推进歌词时间轴，`active_line` 为 None → 显示占位"等待播放"，
  属环境限制，非布局问题（真实歌词走同一 `root.line` Text 路径）。
- 新增截图脚本：`capture-dl-by-pid.ps1` / `list-pid-windows.ps1` / `capture-hwnd.ps1` / `capture-dl-clean.ps1`
  （透明窗叠屏验收用：移到空白处 + 最小化主窗 + hover 显胶囊底）。
- 验证：cargo check/build 通过（16 既有警告无新增），debug exe 01:16 刷新。改动未 commit。

## 28. 台账状态同步 + exe 刷新（2026-12-14 06:11–06:15，slint-migration）
- 用户「更新台账以及exe」。项目里两套台账并存：
  ①桌面 `SONORA-Slint问题看板.html`（41 条 bug，内嵌 `const ISSUES`，无注入源，可直接改）；
  ②`SONOREA/data/migration-v2.json`（29 模块，经 build.py 注入生成 Slint迁移进度-v2.html）。
  用户确认指**①41 条问题看板**。
- 逐条对照磁盘代码证据，把 13 条已修项 status 从 open/fix 升为 done，并在 fix 末尾追加验收说明：
  #7 歌手跳转（artist-ta + credits 逐段匹配 + 删自加图标）、#8 清理残留（push_integration_status）、
  #9 更新/引导弹层（on_show_whats_new/replay）、#14 壁纸弹层按钮、#15 壁纸导入链路（wallpaper_import）、
  #18 MV 内嵌页重做、#20 右键菜单重做、#23 歌词设置/声音入口、#24 下载歌词、#25 导出歌词保存对话框、
  #31 全屏拖动+几何还原、#38 桌面歌词重做、#39 歌单封面可点。
- 保持 fix（部分修、仍有待办）：#21/#22/#35/#36/#37；保持 open（需真机/大改/未修）：
  #2/#3/#4/#13/#16/#26/#27/#28/#29/#30/#32/#33。
- 更新后分布 done 23 / fix 5 / open 13；脚本校验 41 条记录结构完整、括号配平、status/fix 字段各 41。
  备份 `SONORA-Slint问题看板.html.bak-20261214-0614`。
- exe：`src-tauri/target/debug/Sonora-Slint.exe` 代码均早于旧 exe（01:34），增量 build 1s 无重链；
  为落实「更新」touch main.rs 强制重链（21s），时间戳刷新到 06:15:34（88827904 字节）。
- 未 commit。

## 29. 问题看板第二轮/第三轮进度同步（2026-12-14 06:23–06:27，slint-migration）
- 用户「继续更新问题看板，还不是当前进度」。对上一轮保留的 5 fix + 13 open 逐条深挖代码，
  重点核对台账自标的根因 A/B 与带编号的修复痕迹。
- **第二轮再升 done（7 条，共 +7）**：
  - #2 图标四项：我的歌单✨已移除/排序纯图标34×34/喜欢实心heart-filled/音量VolumePopover，均带 #02 引用；
  - #3 根因B：rank_period/rank_metric 真 store + rank_order 按周期取 track_stats/play_events（带 #3 注释）；
  - #4 NavButton 指示条显式 x:0（带 #04）；#13/#16 根因A：SettingsRow 标签去 width:0、改 horizontal-stretch:1；
  - #29 进度条：轨道 bg-active+金色填充、命中区16px、拖动/悬停气泡（带 #29）；
  - #30 队列：行TouchArea垫底+按钮独立命中、勾选写回、封面取色避让。
- **第三轮再升 done（1 条）**：#40 评分弹窗——PlayerMoreMenu page==4 按内容定高180px
  （标题18+星级30+清除46+返回46+padding16+spacing24），星级1–5与清除项齐全，不再裁切。
- **保留状态但补注当前进度**（#21/#22/#26/#27/#28/#32/#33/#35/#36/#37）：注明已做部分与剩余待办，
  例如 #22 设备/倍速/排序已改真列表但播放顺序与EQ预设仍循环；#27 仅 collection 页折叠、library 页无。
- 最终分布 **done 31 / fix 5 / open 5**；脚本校验 41 条结构完整、括号配平、status/fix 各 41。
  备份保留 .bak-20261214-0614（第二轮前）与 .bak-20261214-0626（第三轮前）。
- 仍未关闭（有据可查未修/需真机/需视觉对照）：#21 菜单子页验收、#22 播放顺序/EQ预设下拉、
  #26 详情功能行、#27 library页折叠、#28 首字母条、#32 专辑页视觉对照、#33 失效检查、#35 噪点、#36/#37 关联验收。
- 本轮只改台账 HTML，未动代码，exe 无需重编（06:15 已是最新）。未 commit。

## 30. 剩余 10 项全部关闭（2026-12-14 06:30–07:05，slint-migration）
- 用户「继续完成剩下10项」。按看板剩余 5 fix（#21/#22/#35/#36/#37）+ 5 open
  （#26/#27/#28/#32/#33）逐条落到代码，编译通过后把看板刷成 done 41 / fix 0 / open 0。
- **#21/#36 菜单动作同源**：`App::dispatch_more_action` 成为播放栏与听歌页菜单的统一入口；
  `on_bar_action` / `on_np_action` 都转过去，歌词面板/设置/下载/导出/桌面歌词/封面/定位/AB
  不再落进「未处理」分支。`np_action` 只做基础动作兜底，避免 dispatch↔np 递归。
- **#26 详情页底栏**：全屏态右侧 5 键不再被 `if !cover-fullscreen` 隐藏，音量弹层同步放开；
  PlayerMoreMenu 评分页继续按内容定高。
- **#22 真下拉**：`SelectPill` 新增 `options/current-label/choice-key`，点开列全部候选、点选直接写设置。
  因为 `SettingsCard/SubPanel` 的 `@children` 会让回调里的 `root` 指向内部 VerticalLayout，
  改用 `ChoiceActions` 全局回调桥接（`export global` + 主窗再 export）；Rust 侧 `select_choice`
  直写主题/策略/声道/顺序/速度/歌词语言/高亮/桌面歌词样式/渐变/睡眠/EQ 预设。
  EQ 候选随用户曲线由 `eq_preset_options` 刷新。命中区踩坑：普通 Rectangle 浮层超出父元素边界后
  子项不做命中测试，改成 `PopupWindow`；且选项回调里 `popup.close()` 必须放在最后——提前 close
  会把同一回调里后续的 `ChoiceActions.select` 一起吞掉（GUI 实测：主题由「深色」切到「浅色」成功）。
- **#27/#28 滚动交互**：LibraryPage 从 TrackTable 的 `content-y` 读滚动位置，超过 48px 收起工具条；
  ArtistList 字母条改为 clamp 后的 `rail-pos` 与分段边界判定，末尾不残留高亮。
- **#32 专辑页**：hero 封面/标题按 CSS clamp 随主区宽度收缩，窄窗 gap/padding 同步收紧。
- **#33 失效检查**：`repair.rs` 新增 `fuzzy_match`（归一化标题/歌手 + 时长 + 大小 + 格式评分，
  ≥55 才认领），旧记录不再因指纹/严格匹配失败就一律判「未找到内容一致的文件」；
  失败行写出最接近候选的差异原因。
- **#35/#37**：旋转盘 drop-shadow 移到静态底衬、conic 渐变补过渡色阶；翻译开关统一
  `set_lyric_translation`（bilingual/original 单一键），传输键加 260ms 防连点。
- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml`
  通过（仅既有警告）；debug exe 与看板/文档同步。GUI 验收截图见 `artifacts/final2-*.png`。
- 未 commit。

## 31. 第二轮 10 项（2026-12-14 12:45–13:25，slint-migration）
用户一次给出 10 条问题，逐条落到代码并编译、GUI 截图验收（1322×862 实机窗口）。

- **#1 右键菜单图标偏左**：`MenuTile` 的 17px 定宽图标在 VerticalLayout 里被交叉轴贴左（拉伸对定宽元素无效），
  文字却居中。图标改放进满宽容器 + `x: (parent.width - self.width) / 2`，实测图标中心与文字中心差 <1px。
- **#2 播放条歌手名变「…」**：`FocusScope` 不是布局容器，里面的 Text/TouchArea 拿不到 stretch 宽度。
  改 `width/height: parent.width/height`，长名「ずっと真夜中でいいのに。」完整显示。
- **#3 导入浮层离按钮太远**：页头 100、按钮 36 居中（底边 68），浮层 y 92 → 72，右对齐按钮的 32 内边距。
- **#4 解密/补全弹层太长条**：DecryptPopup 590×760 → 900×600 双栏工作台（左选择+输出 / 右进度+结果 / 底部固定提交）；
  MetadataBatchPopup 590×680 → 840×600（进度卡 + 结果列表撑满 + 折叠说明）。
- **#5 失效检查匹配不上**：两个入口（Tauri / Slint）共用 `repair::repair`，问题在核心而非迁移：
  候选池只收「文件大小与旧记录完全相同」的文件，改过标签/重编码的文件连模糊回退都进不来。
  改为首轮指纹 + 漏配时第二轮全量标签探测；探测用新增的只读 `probe()`（不写封面缓存，避免整库灌进 covers/）。
- **#6 中键拖动列表发抖**：`mouse-y` 是相对行的坐标，滚动→行移动→增量变化→再滚动，正反馈。
  改用「行 absolute-position.y + 行内 mouse-y」的窗口坐标做增量，滚动时两项抵消。
- **#7/#8 工具弹层唤出无效（编辑标签 / 换封面 / 剪取 / 频谱 / 分享 / 智能歌单）**：
  根因是这些弹层是 `PopupWindow`，只能 `show()/close()`，`visible:` 只是普通元素属性，绑上去永远不会弹。
  AppWindow 里对每个 open 属性加 `changed … => show()/close()`，并给弹层补 `close-policy: no-auto-close`
  与 `width/height: root.width/height`（PopupWindow 不接受百分比尺寸——会报 Cannot find parent property）。
  另外新增两个独立页：`TrackDetailsPopup`（歌曲详情：字段表 + 路径 + 统计 + 复制/打开/编辑标签）、
  `LyricsDownloadPopup`（在线歌词候选，点哪条下哪条，替代原来静默抓第一条）。
- **#8 绑定 MV 信息重叠**：MvBindPopup 的候选行原来是普通 Rectangle 里的裸子项（无布局、容器 0 高），
  全部画在 y=0。改 `vertical-stretch: 1` + `ListView`。
- **#9 分享导出**：弹层同 #7 修复；排行榜页新增「分享」；单曲分享图与预览补「收听 N 次 · 评分」，预览显示前 6 行。
- **#10 旧版残留按钮残留**：新增 `assoc-legacy` 计数下发，为 0 时撤掉按钮并显示「没有检测到旧版残留注册」。

验收工具补充：`scripts/post-interact.ps1`（PostMessage / 真实鼠标序列 + 可选 PrintWindow）、
`scripts/raise-capture.ps1`、`scripts/force-focus.ps1`、`win-interact.ps1 -Button right`。
注意：置顶/激活主窗会把已展开的菜单收掉，所以要先置顶再交互，最后用 CopyFromScreen 截图；
被遮挡时 Slint 不重绘，PrintWindow 只能拿到旧帧。
- 未 commit。

## 32. 译文配对错位修复（2026-12-14 14:05–14:20，slint-migration）

**现象**：双语歌词整首错位——原文制作人员信息、未翻译副歌、间奏缺行都会把译文整体推前/推后几行。

**根因**：显示层按下标配对 `lyrics.translations.get(index)`。译文是**独立时间轴**，行数常与原文不同
（`LyricLine` 自带 `time_ms`，`with_translation` 只做 offset 对齐），下标法必然错位。

**真实数据核对**（`Sonora-Slint-0.8.0-portable/data/lyrics`，117 首双语曲 / 原文 6641 行）：
旧下标配对仅 1.6% 的行时间戳一致（即 98% 错位）；按时间戳配对 4950 行完全一致、总覆盖 92.8%。
《群青》前三行 `0/322/644ms` 作词作曲编曲、译文从 `966ms` 第一句开始，旧逻辑整体提前三行。

**改法**（`crates/sonora-core/src/lyrics/mod.rs`，显示层共用一份结果）：

- 新增 `translation_pairs(&Lyrics) -> Vec<Option<usize>>`：保序加权对齐。
  得分 = 容差 − 偏差 + 1，跳过任一侧得 0 分（不罚分），所以时间戳相同的配对永远优先，
  且**顺序不交叉、一条译文只配一次**。
- 新增 `pair_tolerance`：容差 = min(2s, max(0.3s, 本行时长/2))——译文比原文早/晚几十到几百毫秒都能对上，
  但越不过半句去抢下一句的译文；半句内找不到就留空（不猜）。
- 新增 `translation_for(lyrics, pairs, index) -> &str`：取译文并过滤空行、过滤与原文一字不差的重复行。
- 逐字时间轴（qrc/yrc/ttml）与纯文本歌词：有 `[offset:]` 平移已由 `with_translation` 处理；
  无时间戳的纯文本歌词退回按行序对应（此时别无依据）。缓存与 `user_delay_ms` 不动（延迟只平移时钟，不改时间戳）。
- 显示层（`slint-app/src/main.rs`）：新增 `AppWindow::lyric_pairs`，`sync_lyrics` 载入歌词时算一次，
  面板行模型 `lyric_rows` 与桌面歌词 tick 都读这份配对；「译」按钮与桌面 `has_translation`
  改为「真的有句子配上译文」才可用。

**验证**：`cargo test --lib`（375 项，含 4 项新增配对用例）通过；`cargo check`（slint-app，
`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz`）通过。用便携版真实缓存跑临时校验
（已删除）：117 首双语曲全部按时间戳配对、无「译文=原文」泄漏。

**待办**：GUI 实机回归需人工双击启动（听歌页歌词面板 + 桌面歌词各看一首带制作人员信息的双语曲）。
旧 Tauri 壳**没有**这个问题：`app/js/lyric-data.js` 的 `translationFor` 一直是就近时间匹配
（|Δt| 最小、固定 800ms 容差），只有纯文本歌词才按下标——是 Slint 移植时丢掉了这套逻辑。
core 的新实现是它的严格加强版：保序（不交叉）、一条译文只配一次、容差按半句自适应而非固定 800ms
（真实数据里译文普遍比原文早 150–600ms，固定 800ms 会漏配，半句自适应同样覆盖）。

## 32. 桌面歌词 / 系统托盘按原版重做（2026-12-14 13:55–14:40，slint-migration）
用户「重新设计 桌面歌词对齐原版 重新设计系统托盘对齐原版」。

### 桌面歌词（app/desktop-lyrics.html + desktop-lyrics.css → Slint）
- 版式：根容器 padding 29/12/7、圆角 8；顶部工具条 inset 1px/8px、高 27、居中、gap 3；
  按钮 25×25（圆角 5、图标 15），顺序对齐原版：
  返回主窗 ｜ 上一首 播放 下一首 ｜ 双语 样式 穿透 锁定 关闭；分隔线 1×12。
- 悬停才出现工具条与 68% 胶囊底（原版 lyrics-only），歌词区可拖动窗口，右下角 12×14 宽度手柄。
- 已唱/未唱按当前句进度切成两段分别着色（原版逐字渐变的近似），描边仍是 8 向偏移副本；
  译文行字号 clamp(12px, font*.55, 24px)。
- 穿透：`native_win::set_click_through` 给 HWND 加 WS_EX_TRANSPARENT，
  `start_lyrics_wake` 每 40ms 查光标，落在顶部 29px 工具条带里就临时恢复交互，离开再穿透
  （原版 desktop-lyrics-wake 的同一套语义）。
- 踩坑一：**按下鼠标时 Slint 会把 has-hover 清掉**，`if hovered` 的工具条当场从命中树里消失，
  表现为「工具条看得见点不动」。收起改成 260ms 延迟（Timer），并且 hovered 由窗内 TouchArea
  直接赋值（in-out），不再走回调往返。
- 踩坑二：**WindowMoveArea 会铺满父级**，不按自己写的 y/height 做命中，声明在它后面的元素才在上面。
  工具条原来声明在拖动区之前，所有点击都被拖动区吃掉。
- 踩坑三：`with_winit_window` 在 show() 之后立刻调可能拿不到 HWND，穿透要在显示后的回调里套。

### 系统托盘（app/tray-panel.html + tray-panel.css → Slint + Win32）
- Slint 的 `SystemTrayIcon` 只有 `clicked`（左键），右键固定弹原生 Menu，拿不到右键事件，
  也没有曲目行/圆形播放键这类自绘能力。改为 `slint-app/src/tray.rs` 直接 `Shell_NotifyIconW`：
  隐藏窗口收 `WM_APP+1` 回调，左键 → 唤出主窗并切到正在播放页；右键 → 弹 TrayPanel。
- 图标：五条竖条品牌标按 4×4 超采样生成 32×32 BGRA + 1bpp 掩码，`CreateIcon` 出 HICON；
  `TaskbarCreated` 广播时重挂（资源管理器重启不丢）。
- 面板（168×264，对齐 tray-panel.css）：曲目行（唱片图标 + 歌名两行 + 歌手单行）、
  上下一对分隔线夹住的 38/44/38 圆形传输键（主键用金色 #c9a66f）、
  贴底三行「打开主窗 / 恢复歌词点击 / 退出」。
- 定位：`Shell_NotifyIconGetRect` 取图标矩形 → 水平居中、上方 10px，再夹到屏幕内；
  执行动作即收，失焦且指针已离开 600ms 后收（部分窗口拿不到前台激活，只按前台判断会闪现即消失）。
- tooltip 跟随播放状态：「声屿 Sonora · 正在播放 / 已暂停」+「歌名 · 歌手」。
- 注册失败退回 Slint 自带托盘（左键唤出 + 菜单），保证「关闭到托盘」后仍有入口。
- App 持 Slint 句柄不是 Send，托盘线程只置 `tray_pending` 标志位，由 100ms tick 在 UI 线程消费。

验收：`SONORA_SLINT_DESKTOP_LYRICS=1` / `SONORA_SLINT_TRAY_PANEL=1` + `SONORA_SLINT_MOCK=2`，
截图 `artifacts/dl-final.png`、`dl-final-toolbar.png`、`tray-panel2.png`、`tray-flyout.png`；
穿透用 `scripts/read-exstyle.ps1` 核到 0x40130（开）↔ 0x40110（关），
唤醒路径实测「指针进工具条 → 恢复点击；离开 → 重新穿透」。
- 未 commit。

## 33. 只读审查修复三连 + 交付对齐（2026-12-14 17:50–18:10，slint-migration）

静态审查报告指出三类实质问题，本轮逐一修复：

### repair.rs 模糊匹配自动合并防串版（P0）
- 原逻辑：指纹/严格匹配都没中时按标题+歌手+时长+大小打分，55 分即入候选，
  且带指纹的旧记录走模糊回退时会直接取 `candidates[0]` 合并——标题/歌手全等
  就有 60 分，现场版/录音室版/重制版会互相串，收藏歌单历史并到错版本。
- 修复：抽出 `fuzzy_auto_choice`——最高分 ≥ 90 且领先第二名 ≥ 10 分才自动采用；
  歧义候选一律失败，reason 引导用户走「单曲定位」人工选择，原关联保持不动。
- 4 个单元测试锁行为：版本变体入池不自动合并 / 明显胜出自动采用 / 并列拒绝 / 转码体积差拒绝。

### 歌词下载页串歌（P1）
- 原逻辑：搜索/下载结果用共享槽且无请求标识，A 的搜索没返回就切到 B，
  `lyric_dl_active` 门闩还会让 B 的搜索直接 return，A 的候选随后回填 B 的页面，
  点选会把 A 的歌词存给 B（还可能覆盖 B 已有歌词）。
- 修复：引入页面纪元 `lyric_dl_page_epoch`，每次打开下载页 +1；结果槽携带纪元，
  tick 只认当前纪元的结果，过期结果丢弃（下载完成且页面已切走时改走 toast 通知）。
  去掉 active 门闩。

### 批量补全「手动核对」按曲打开（P1）
- 原逻辑只关弹层+弹提示让用户自己去听歌页找入口。现按任务 kind 路由：
  歌词任务直接打开该曲歌词下载页、封面任务打开封面编辑器（menu_ctx 指向目标曲目）。

### 交付对齐
- 未跟踪关键文件入库（native_win/tray/wallpaper/tray-panel/eq-scale/package-slint-portable
  等全套），提交 `bbf6e0f`。
- release 重建（+1.97.1 --offline，skia 走本地缓存，缓存副本已补到
  `~/.cargo/skia-cache/`），便携包 `Sonora-Slint-0.8.0-20261214-portable`
  （exe 与源码同刻，zip 1120.8 MB + SHA-256）。data 复用 0.8.0 便携包数据
  （slint-test-data 被运行中的 debug 版锁定）。
- 台账：`done` + 残留 `pk` 16 条清空（pk 只在 s="part" 时参与加权，done 不受影响，
  统计含义已核实），snapshot 刷新到 2026-12-14，看板重新注入。
- 验证：sonora-core 379 通过 / slint-app 16 通过 / npm test 171 通过。

## 34. 文件身份与交付链路第二轮审查修复（2026-12-14 18:20–19:40，slint-migration）

两份只读审查（文件指纹专项 + 迁移第二轮）落地修复，提交为单个 fix 提交：

### repair.rs 指纹冲突彻底封死（P0）
- 三层候选选择抽成 `auto_candidates`：**带指纹的旧记录指纹没命中时，永不自动合并**。
  严格标签全等、模糊满分都不作为依据——440Hz vs 880Hz 对照实验证明全字段一致的
  不同音频会被全等命中后错误合并。这类记录失败并引导「单曲定位」人工确认。

### 单曲定位人工确认（P0）
- 新增 `library::relocate_track_confirmed`：用户在定位框**明确选中具体音频文件**
  即允许大小/指纹变化（改标签/转码/替换都能找回）。`build_track(existing)` 保持
  曲目 ID，收藏/歌单/历史/歌词全保留；指纹重算为新文件内容哈希。
- 三个入口（修复行/右键/播放条）统一走 `relocate_track_flow`：文件框优先
  （明确选中=确认替换），取消再给文件夹框（严格匹配的目录级找回）。
- 旧逻辑大小/指纹一变就拒，与「批量修复失败→建议单曲定位」形成死循环，是
  「根本不认文件」感受的主因。

### 便携音乐自动重定位（P0，39 首失效的根因）
- `repair::relocate_portable_music`：便携目录改名/升级/搬迁后，失效路径按最后
  一个 `\data\` 截出相对后缀，在当前 data 目录与便携根里按相对路径（兜底文件名）
  找同尺寸候选，**SHA-256 一致才更新路径**。曲目 ID 不变。无指纹记录不自动定位。
- 双端接入启动流程（Slint main + Tauri setup），对齐封面缓存的 relocate_cached_covers。
- 集成测试：指纹一致重定位 / 同名同尺寸指纹不符拒绝 / 原路径保留。

### 资料包导出/恢复（P0）
- 导出对齐 Tauri 布局：`data/` 前缀 + `manifest.json`（逐文件 bytes/sha256/method +
  manifest_digest，与 Tauri 端同一规范文本互验）。Slint 导出的包现在 Tauri 也能恢复。
- 恢复改**暂存模式**：解压到 `data/.restore-pending` 并留标记，不写活动 data；
  下次启动在 `Db::open` 前由 `apply_pending_restore` 整份应用（redb/WebView 句柄
  那一刻不存在），原库留 `library.redb.pre-restore` 备份可回退。
- 逐文件校验 size+sha256+清单完整性，包被改写直接拒绝。回环测试锁全部行为。

### 本地更新链路（P0）
- 版本解析接受预发布后缀（`0.8.0-slint.1` → 取三段主版本比较）。
- 更新包白名单/校验/重启目标跟随 `current_exe` 文件名（Sonora-Slint.exe），
  不再硬编码 Sonora.exe——Slint 更新包此前永远过不了校验。
- 更新完成改 `quit_event_loop` 正常收尾（引擎关闭、续播保存、锁释放），
  新版 `--sonora-updated` 轮询等锁最长 15 秒，重启时序冲突消除。

### 系统集成（P1）
- 单实例锁名按资料目录 FNV 派生：不同便携目录/测试资料互不顶掉。
- 文件关联 `%1` 消费：曲库内音频直接播放；新文件 `scan_files` 导入后自动播放
  （单曲队列）；视频走拖拽导入的 MV 索引；已运行实例经 `data/.open-files.json`
  转发（第二个实例写入、tick 消费）。
- 批量修复：勾选范围传入 `repair_selected`（没勾=全库）；整体失败不再被
  `result.ok()` 吞掉，走错误 toast。

验证：sonora-core 383 通过（+4）/ slint-app 17 通过（+1 回环）/ npm test 171 通过。
未处理（需要专门设计）：独立音频内容指纹（忽略标签变化的身份层）、声学指纹、
非便携版默认资料目录迁移流程、体验包/发行包/个人迁移包区分。

## 35. 第三轮验收三项收尾（2026-12-14 19:10–19:35，slint-migration）

验收报告（`e2a773f` 复核）指出的三个遗留项全部关闭，提交 `18eeb14`：

### 人工定位去重与关联保护（P0，已复现项）
- `relocate_track_confirmed` 新增 `on_conflict` 回调：目标文件已属于其他曲目
  （指纹相同或路径相同）时回调询问——「是」= `merge_tracks` 合并（对方记录移除，
  收藏/歌单/播放历史经引用重放转移到本曲目），「否」= 报错取消、双方原样。
- 测试锁两分支：合并后 A 保留/B 移除/收藏与播放计数迁移；取消后双方不变。

### 替换前差异对照（P1）
- 定位流程选中具体文件后先弹原生对话框：新旧文件的标题/歌手/时长/格式/大小、
  内容指纹相同/不同一屏对照，「是」才替换。误选文件不再无感改变歌曲关联。
- 目标已入库时二次询问「合并关联 / 取消定位」。

### 资料包恢复失败自动回滚（P0，静态审查项）
- `apply_pending_restore` 重写：待恢复标记**成功后才删**（旧实现先删，失败后状态
  不可判定）；每个将被覆盖的文件先改名留 `.pre-restore` 备份；任何一步失败
  （含 create_dir_all 失败）逆序回滚——新内容**送回暂存**（保证下次重试完整，
  这是初版回滚的缺陷，测试直接锁住）、备份复位（含 library.redb）。
- 回滚成功 → 启动继续（资料与恢复前一致）；回滚也失败 → 启动方 `process::exit(1)`
  拒绝启动（此时尚未开库/引擎，无资源需要清理）。
- 回滚注入测试：lyrics 目标父目录被文件占位 → 应用失败 → 三项资料全部复位、
  无 `.pre-restore` 残留、标记与暂存保留 → 修复后重试成功、库备份留存。

验证：sonora-core 384（+1）/ slint-app 18（+1 回滚）/ npm test 171。

## 36. 第四轮验收：恢复回滚异常分支封闭（2026-12-14 22:40，slint-migration）

第四轮验收注入复现「备份清理失败绕过回滚且谎报成功」，本轮彻底封闭：

### apply_pending_restore 重构（P0）
- 失败路径统一：**所有写入失败**（清理旧备份、备份改名、目录创建、搬入）都经过
  同一个 `fail()` 出口——先回滚，再按回滚实际执行结果分类
  （`ApplyFailure::RolledBack` / `RollbackFailed`）。
- 废除启发式推断：旧实现外层凭「library.redb 存在且非空 + 标记存在」猜回滚成功，
  新库同样满足这些条件会骗过判断。现在 `rolled_back` 只来自回滚流程的真实结果。
- 回滚内部失败不再被忽略：新内容送回暂存失败、备份复位失败都计入回滚结果
  （收集首个错误，循环继续处理剩余文件，尽量多恢复）。
- 启动行为：`rolled_back=true` → 继续启动（资料与恢复前一致）；
  `false` → `process::exit(1)` 拒绝启动（尚未开库/引擎）。

### 新增注入测试
- `bundle_apply_rolls_back_when_backup_path_is_blocked`：库先替换成功 → 下一个
  歌词文件的 `.pre-restore` 备份路径被同名**目录**占用 → 清理旧备份失败 →
  断言完整回滚（库回到 old、歌词复位）、标记与暂存保留、新库内容回到暂存、
  `rolled_back == true` 且错误信息指明「清理旧备份失败」。

### 多冲突记录全部展示（P1）
- `relocate_track_confirmed` 的 `on_conflict` 改为回调**整个冲突数组**，
  UI 提示展示冲突总数与受影响歌曲清单（最多列 3 条 + 「等 N 首」），
  用户确认一次即合并全部——不再只显示第一条而默默合并多首。

### 验证
- 回归测试 573 全绿（core 384 / slint 18 / npm 171）；npm 的
  test-player-sync.mjs 有一次偶发失败，单跑复验 9/9 通过。
- slint-app 的 cargo check 当前被**进行中的 UI 编辑**（track-table.slint:271
  ListView 规则）阻塞，属用户未提交工作，未处理。

## 37. 验收清单 S001–S005 修复（2026-12-16 13:10–13:35，slint-migration）

按《声屿迁移验收》S001–S005 的五条人工对比整改项落到代码：

### S001 三个列表滚动折叠页头（音乐库 / 我喜欢 / 最近播放）
- `LibraryPage` 统一 `scroll-pos`：歌曲页签读 `song-scroll`（TrackTable.content-y），
  专辑/歌手/视频页签通过 `scroll-moved` 回调外抛偏移（正向 px）。`can-fold` 改为
  `!bulk && !searching`（内容不足一屏时偏移恒 0，不会误折）；阈值对齐原版
  `>96px` 收起、`<8px` 展开、中间区段保持现状；保留 220ms fold 过渡与减少动效直切。
- 专辑/歌手页签一直没接滚动位置，此前仅在歌曲页签折叠；本次覆盖全部页签。

### S002 页签切换内容滑入
- `LibraryPage` 页签内容包进 `tab-content` 容器，`tab-slide/tab-fade` 按 `tab > tab-prev`
  取 ±24px 方向；1ms Timer 第二拍回 0/1，走 `ease-out` 220/180ms；减少动效直切。
  切页签同时复位滚动、折叠态与页内浮层，避免上页排序/显示列面板残留。

### S003 专辑 / 歌手 / 视频隐藏排序与显示列
- 工具条排序按钮、显示列按钮及各自 8px 间距包 `if root.tab == 0`；
  排序下拉 / 显示列浮层加 `tab == 0` 守卫；视频页签对齐原版隐藏整条工具条
  （`if root.tab != 3`）。搜索框聚焦改由 `SearchBox.focus-request`（绑定
  `root.searching`，false→true 时 `input.focus()`）驱动，避免条件工具条内 id 在根作用域不可见。

### S004 批量模式可单选 / 取消 / 全选
- `AlbumTile` / `ArtistEntry` 增加 `selected: 0/1/2` 组勾选态；`AlbumGrid` / `ArtistList`
  增加 `bulk` 与 `toggle-group(id)` 回调，渲染原版 `.group-checkbox`（专辑 10/10、
  歌手 12/30），选中卡片描边 + `bg-active`。
- Rust 新增 `toggle_group_selection`（整组全选则全取消，否则补齐）与
  `sync_group_selection`（在 `sync_selection_ui` 尾调用，只改变化的卡片行）；
  `AppWindow` 与三个 `LibraryPage`（0/6/7）接通 `toggle-group`。
- 页签切换时接上 `on_library_tab_changed` → `clear_selection()`（原版点页签清空勾选）；
  视频页签无工具条，无批量入口。

### S005 歌手字母索引 A–D/高亮错位根因
- 原版歌手排序是「字母段位次 → zh-CN collator」，Slint 侧此前只按 GB18030 全串
  字节序：数字/符号（#）排到最前、大写/小写拉丁重复一遍 A–Z、汉字再来一遍 A–Z，
  字母段不连续导致 `r.offset/end` 被后来的同字母段覆盖、rail 与内容错位。
- sonora-core 新增 `library::artist_sort_cmp`（段序 A…Z→#，段内 `pinyin_cmp`），
  `build_library_models` 改用该比较器；`artist_initial` 仍按 GB 字节近似（已知近似）。
- 新增单元测试 `artist_sort_keeps_letter_groups_contiguous` 锁定段序单调与 # 置末。

### 验证
- `sonora-core`：`cargo test --lib --offline` 385 passed（含新增 1 项）。
- `slint-app`：`cargo check` / `cargo test --offline` 19 passed / 2 ignored。
- 真机截图（`slint-app/shots/fix-001-*.png`，1322×862，mock）：歌曲页排序/显示列在；
  专辑/歌手页仅剩搜索/定位/批量；歌手页 A 段（Aimer / Aiobahn / 阿YueYue）连续、C 段跟随、
  字母条 A 高亮正确；专辑/歌曲列表布局与滚动容器正常。
- 交互类（勾选、页签滑动）受本机前台激活限制未做自动点击截屏，留 GUI 人工复核。

## 38. 验收清单 S002 / S004 / S005 复核修正 + 曲库滚动条（2026-12-16 14:05–14:35，slint-migration）

按用户实测反馈修正 §37 的偏差：

### S002 真实原意 = 侧栏选中滑块（不是页签内容滑动）
- 回退 §37 加的 `LibraryPage` 页签内容滑入容器（它带 `clip: true`，还把 TrackTable /
  AlbumGrid / ArtistList 推到右侧 padding 的自绘滚动条一起裁掉了）。
- 按原版 `motion.css` 的 `#nav-slider` 重做：`Sidebar` 根部声明单个容器级滑块
  （x 14、宽 sidebar-28、高 44、`bg-active`、圆角 radius-s），`slider-y` 绑定当前
  主导航项（音乐库/收听排行/MV/我喜欢/最近播放/设置）的布局 y；`animate y` 200ms
  ease-out、opacity 140ms；首帧 Timer 置 `slider-anim` 跳过初始动画；歌单详情
  （current 9）隐藏。`NavButton` 去掉自加的 3px 左侧指示条，active 底色改由滑块承担
  （active 时按钮本体透明，仅非 active hover 显示 bg-hover）。AppWindow 向 Sidebar 传 `reduce-motion`。

### S004 专辑 / 歌手页签补「播放全部」+ 勾选更容易
- 工具条「播放全部」不再只在歌曲页签显示（原版专辑/歌手页签同样有）；批量模式下
  「全选」紧跟播放全部，不再因 100px 空槽悬在中间。播放仍走各视图的 `play-all`。
- 分组勾选框命中区放大到 30×30（视觉 18×18 白底 + 投影，位置对齐原版 .group-checkbox），
  解决「不好勾选」；另加验收开关 `SONORA_SLINT_BULK=1`（启动即进批量模式，便于截图核对）。

### S005 字母栏精度与拖动
- 根因补充：点击落点后 `rail-pos = -content-y + 8` 在 f32 下可能略小于分段头 offset，
  `offset <= rail-pos` 严格比较会落到上一个字母（点 M 亮 L）；另原实现只响应 click，
  按住划过字母栏要等松手才反应。
- 修法：`rail-edge = rail-pos + 0.5px` 容差 + 跳转落点改为 `offset - 7px`（高亮 = offset+1）；
  字母栏加整条透明 `TouchArea` 覆盖层，`pointer-event` 在 down / 按住 move 时用
  `rail-jump-at(mouse-y)` 按 `floor((y-8)/15)` 实时定位，支持按住上下滑选。

### 曲库三入口 + 内分页自绘滚动条
- 去掉页签内容 wrapper 的 clip 后，TrackTable（`scrollbar-offset: 23`）、AlbumGrid、
  ArtistList 的滚动条恢复可见；三处 thumb 颜色由固定白色半透明改为随主题
  （dark #ffffff2e/#ffffff55，light #1d243033/#1d243057）。
- 最近播放「视频」页签补自绘滚动条（x = width + 23、6px、36px 最小 thumb、可点击/拖动，
  与其它页签同款），并接 `other-scroll` 给页头折叠。

### 验证
- `cargo check` / `cargo test --manifest-path slint-app/Cargo.toml --offline`：19 passed / 2 ignored。
- 截图 `slint-app/shots/fix2-{songs,album-bulk2,artist-bulk2,ranking}.png`（1322×862 light mock）：
  歌曲页与专辑/歌手页右侧滚动条可见；专辑/歌手批量模式显示「播放全部 + 全选」与分组勾选框；
  侧栏滑块在音乐库 / 收听排行位置对齐正确。

## 39. 验收清单 S006–S010 修复（2026-12-16 17:40–18:05，slint-migration）

### S006 歌手字母栏拖动响应与末段高亮
- 根因：`pointer-event` 的 move 事件在 Slint 里 `button == Other`，之前判断 `button == left`
  导致按住拖动完全不跳，只在按下的那一点生效（看起来像「划过一串字母才反应 / 点 M 停在 L」）。
  改为 `moved` 回调里按 `self.mouse-y` 连续跳转，`pointer-event` 只负责 down 首跳。
- 滚动高亮：滚到列表底部时最后一段若比视口短，分段头越不过视口顶，会残留上一字母高亮；
  新增 `rail-bottom`，到底时把 `rail-pos` 锁到 `content-h - 1px`，末段 `end = content-h` 命中。

### S007 收听排行去冗余说明
- `list-page.slint` 删除筛选条下的口径说明整段；`refresh_view(1)` 的副标题由
  「N 首有播放记录 · 累计 · 按播放次数」收敛为「N 首」。

### S008 / S009 收听排行分享图：真实文字 + 封面 + 预览
- 新增 `slint-app/src/share_image.rs`（Skia 栅格）：用系统微软雅黑/粗体绘制文字，
  按原版 `rankingImageOf` 版式输出 1080 宽 PNG：渐变背景 + 光晕、圆角内容卡、标题
  「收听排行榜」、副标题「累计榜 · N 首上榜歌曲」、分隔线、隔行圆角底、名次、52px
  圆角封面（无封面用主色底 + 首字）、歌名/歌手、右侧次数（按当前指标：N 次 / 约 m:ss）、
  「仅展示前 24 名」与右下角水印。歌单/单曲分享也改为真实文字卡片，不再画纯色方块。
- `ShareState` 替换为 `ShareSpec`（含 `ShareKind`、排行 `rows`、主色取样）；
  `open_share_ranking` 取当前周期/指标与真实封面，`slug` 改为 `收听排行-累计榜/本周榜`。
- 预览：`ShareImagePopup` 改为显示 `share_image::render` 生成的真实 PNG（同渲染函数，
  预览=导出），弹层放大到 720×640；开关水印时重新渲染；关闭弹层删除临时预览文件。
  验收开关 `SONORA_SLINT_SHARE=1` 启动即打开排行分享弹层。

### S010 MV 封面缩略图
- 根因一：启动流程从未调用 `load_videos()`，只有添加/绑定/删除视频后才读统计库，
  冷启动进 MV 页恒为 0 个视频；在 `apply_scene` 后补一次 `app.load_videos()`。
- 根因二：随包 ffmpeg 精简掉了 png 编码器，`extract_frame` 直接输出 .png 必失败；
  改为 `-c:v bmp -f image2` 抽到临时 `.tmp.bmp`，再用 image crate（开启 `bmp` feature）
  转存 `<hash>.png`；旧版 `<hash>.bmp` 缓存同样先转 PNG 再交给 Slint（Slint 不读 BMP）。

### 验证
- `sonora-slint`：`cargo test --manifest-path slint-app/Cargo.toml --offline` 20 passed / 2 ignored
  （新增 `share_image::tests::ranking_share_renders_real_text`）。
- 截图（1322×862 light mock）：`shots/fix3-ranking.png`（标题「收听排行 / 152 首」、无说明段）、
  `shots/fix3-share-popup.png`（弹层显示真实排行预览图）、`shots/fix3-mv3.png`（2 个 MV 均显示
  抽帧封面）、`shots/fix3-artist.png`（歌手页字母栏正常）。
- 实际预览 PNG 1080×2104，标题/副标题/封面/次数均为可读文字与真实数据。

## 40. 歌手页滚动抖动根因修正（2026-12-16 18:20–18:45，slint-migration）

用户反馈：歌手分页向下拖动滚动时，右侧字母栏上下跳动、自绘滚动条来回飞。复核定位到根因：

- `ArtistList` 用 `ListView` 承载 38px 字母头 / 86px 歌手行这类**不等高**行。Slint 的
  ListView 布局用 `cached_item_height`（总高/条数）做锚点估算；页头折叠动画每帧改变
  列表视口高度时，布局重算会微调 `content-y`，经 `changed content-y → scroll-moved →
  other-scroll → scroll-pos` 回流到 `header-collapsed` 判定（96px 阈值、220ms 折叠动画），
  形成折叠/展开来回振荡，字母栏（居中随高度移动）与滚动条（按高度/偏移算 thumb）一起抖。
- 修法：歌手页改用 `Flickable` + 绝对定位行（`ArtistEntry.top` 由 Rust 侧按 HEAD_H/ROW_H
  累计算出），不再有行高估算与 content-y 自修正；页头折叠改变高度时 `content-y` 保持不变。
- 同时把三处滚动条拖动改为「锚定式」：按下时冻结轨道/滑块几何与窗口坐标，
  `moved` 里用 `absolute-position.y + mouse-y - 锚点` 计算位移，不随折叠动画中
  高度/比例变化而漂移；字母栏拖动同样改用窗口坐标锚点。Flickable/ListView 均显式
  `mouse-drag-pan-enabled: false`（与原版桌面端一致，滚轮 / 自绘滚动条 / 字母栏仍可滚）。

验证：`cargo test --offline` 20 passed / 2 ignored；截图 `shots/fix4-artist.png`（1322×862 light mock）
歌手页行位置与字母头/分隔线与改前一致。

## 41. 验收清单 S011–S015 修复（2026-12-16 18:30–19:05，slint-migration）

### S011 MV 卡片两行标题左缘不一致
- 根因：标题 `Text` 放在标题行 `HorizontalLayout` 里靠 `horizontal-stretch: 1` 撑宽，
  换行后布局按各行首选宽度重新摆放，第二行起点偏移；同时不可见的 `VideoMark`
  （`visible: false`）仍占 24px + 间距，使无徽标卡片换行宽度也与原版不同。
- 修法：标题改为绝对定位 `Text`（`x: 0`、显式 `title-width`、`horizontal-alignment: left`、
  `wrap: word-wrap` + `overflow: elide`）；徽标改为 `if badge != ""` 条件渲染并绝对定位，
  菜单钮同样绝对定位到右上，取消该行 HorizontalLayout。

### S012 时钟图标偏移 + 误显示文件大小
- 元信息行 `HorizontalLayout`（外层与内层）补 `cross-axis-alignment: center`，时钟图标与时长同中线。
- `main.rs` 的 `refresh_mv` / 最近播放视频页签两处 `MvRow.meta`：由 `file_size MB` 改为
  `duration_ms > 0 ? fmt_ms(duration_ms) : ""`（与 `mv-card.js` 一致，未播放视频无时长行）。

### S013 MV 搜索框图标底黑、输入区白
- 根因：容器是半透明主题底色，内部 `std-widgets` 的 `LineEdit` 自带 Fluent 白色底与边框，
  深色下割裂成「图标黑底 + 白输入框」。
- 修法：`mv-page.slint` 去掉 `LineEdit` 导入，改自绘 `TextInput`（透明底、无边框）+
  同容器占位文字，整个搜索框共用一块圆角底色；`search-text` 绑定页面内输入内容。

### S014 整理菜单飞到左上角
- 根因：下拉用 `PopupWindow`，坐标在 `show()` 瞬间快照，且从未设置锚点，默认落在左上角。
- 修法：改为主窗页面内绝对定位浮层 `org-open`：坐标实时绑定「整理」按钮
  `org.absolute-position`（右缘对齐按钮右缘、下方 6px），窗口移动/缩放后仍跟随；
  全页透明 `TouchArea` 点外部收起，选中「扫描视频文件夹 / 刷新列表」后先收起再执行。

### S015 切倍速留在当前页（保留项核对）
- `video_set_speed` 只写 `video-play-speed` / `video-play-speed-label` 并向内核发
  `speed` 控制，不修改 `current-view`、`video_embedded`、`video_visible`，也不调用小窗显示；
  内嵌页倍速菜单回调 `set-speed → root.video-set-speed → app.video_set_speed` 链路已接通，
  不复制原版「切倍速误弹小窗」问题。补注释锁定该约束。

### 验收清单文件
- 按用户要求不写入 `声屿迁移验收.html`（此前追加的区块已还原，文件内容与本轮修改前一致），
  人工验收路径仅在本记录与对话回复中提供。

### 验证
- `cargo check` / `cargo test --manifest-path slint-app/Cargo.toml --offline`：20 passed / 2 ignored。
- 截图（1322×862，mock + `slint-test-data`）：`shots/fix5-mv.png`（浅色：首卡显示 4:50 与
  居中时钟、统一搜索框、两行标题左缘一致）、`shots/fix5-mv-dark.png`（深色搜索框无白框）、
  `shots/fix5-mv-organize.png`（整理菜单贴按钮右缘下方）、`shots/fix5-mv-moved.png`
  （窗口右移下移 120/60 后菜单仍贴按钮）。S015 为代码路径核对，交互点击留 GUI 人工复核。

## 42. 验收清单 S016–S020 修复（2026-12-16 22:10–22:55，slint-migration）

### S016 字幕与画面弹层对齐原版尺寸/层级
- `video-stage.slint`：`StagePanel` 增加 `pad/gap/radius`（字幕与画面弹层用原版
  `.video-menu` 值：宽 280、padding 18、gap 14、radius 14）；新增 `StageCheck`（显示字幕）、
  `StageSelectBox`（画面比例 / 字幕轨道下拉样式）、`PanelButton`（34 高描边按钮 + 可选图标）、
  `StageRange`（140px 滑杆）。
- 字幕弹层：标题 15px / 显示字幕勾选 / 字幕轨道 / 加载 SRT·ASS… /（入库且绑定时）
  为歌曲与此 MV 关联字幕… / 字幕大小 16–72 / 字幕颜色色块 / 原版提示语。
- 画面弹层：标题 15px / 画面比例（适应·完整画面 ⇄ 铺满·等比裁切 ⇄ 拉伸·填满画面）/
  旋转 90° / 用当前帧做封面 / 恢复自动封面 / 原版提示语；弹层右缘对齐触发钮右缘、
  底边在触发钮上方 10px。
- Rust（`main.rs`）：`update_video_preferences` 持久化到 `app_settings`（写回前保留运行时
  音量/静音/倍速再推 `preferences` 给内核）；新增 toggle-subtitles、cycle-subtitle-track、
  associate-subtitle（写 `video_subtitles`，内嵌字幕优先）、set-subtitle-size、
  cycle-subtitle-color、cycle-fit、set-cover / reset-cover（`video_shots::save_frame_cover`
  / `reset_custom_cover`，保存当前内核帧 PNG 前先按 snapshot.rotation 旋转）。
- 画面显示层按 `video-fit` 使用 `ImageFit.contain/cover/fill`，旋转后的竖画面同样生效。

### S017 画面旋转 90° 无效
- 根因：libmpv render API（vo=libmpv）不应用 `video-rotate`，内核只改了属性、输出帧没变。
- 修法：`crates/sonora-core/src/video/mod.rs` 的 rotate 只记录 `snapshot.rotation`；
  `slint-app/src/main.rs` 新增 `video_frame_image(frame, rotation)`，由
  `video_shots::rotate_rgba` 对 RGBA 帧做顺时针 90° 步进旋转；帧缓存键
  `video_frame_key(serial, rotation)` 把旋转角并入高位，暂停时旋转也会重绘一帧；
  内嵌页与小窗两条渲染链路共用。新增旋转单测（2×1 像素 90/180/270/360）。

### S018 独立小窗紧凑
- `video-window.slint` 重写为原版 460×276（原 960×600）：画面铺满整窗，
  顶部标题/置顶/收回/关闭条与底部传输条改为压画面的深色渐变浮层
  （原版 video-window.css 固定配色 #08090b / #c9a66f / #f1efec）；
  底部同排：播放、进度（可点拖）、时间、音量图标 + 52px 滑杆（仅按下拖动改值）、倍速按钮。

### S019 向上箭头用途不明 → 图钉 + 悬停提示
- 小窗标题条该按钮改用原版 `locate-fixed` 图标（置顶开关），并新增悬停气泡：
  「取消置顶 / 小窗置顶」；同时给收回「收回主窗」与关闭「关闭小窗」补同类悬停提示。

### S020 小窗倍速菜单直接选档位
- 小窗倍速按钮改为展开 8 档菜单（0.5/0.75/1/1.25/1.5/2/3/4×），当前档带 ✓；
  `VideoWindow` 回调由 `cycle-speed` 改为 `set-speed(float)`，接通现有
  `video_set_speed`；33ms 定时器同步 `speed` 与 `speed-label`，菜单点击置 swallow 防误触暂停。

### 验证
- `cargo test --manifest-path slint-app/Cargo.toml --offline`：21 passed / 2 ignored；
  `cargo test --manifest-path crates/sonora-core/Cargo.toml --lib --offline`：385 passed。
- 真机截图（1322×862 主窗 / 460×276 小窗，`slint-test-data` 第二支 MV）：
  `slint-app/shots/fix6-subtitle.png`、`fix6-display.png`（280 宽弹层与逐项内容）、
  `fix6-rotated.png`（旋转后竖画面）、`fix6-small.png`（460×276 紧凑小窗）、
  `fix6-small-pin.png`（置顶悬停提示）、`fix6-small-menu.png`（8 档倍速菜单）、
  `fix6-small-15.png`（选 1.5× 后按钮更新）。
- 按用户要求未写入 `声屿迁移验收.html`（文件保持原样）；人工验收路径写在回复中。

## 43. 第五轮体验修复：下拉列表 / 小窗外弹倍速 / 应用内自动小窗 / 徽标位置（2026-12-16 23:40–2026-12-17 00:15，slint-migration）

### 1) 小窗标题条补「切回对应歌曲」+ 切歌回音乐库
- `video-window.slint`：标题条按原版顺序 pin →（绑定歌曲时）music「切回对应歌曲」→ 收回主窗 → 关闭；
  `bound` 属性和 `to-audio()` 回调由 33ms 定时器按 `snapshot.bound_id.is_some()` 同步；
  `head-btns` 宽度随绑定态 111px / 84px 调整标题可占宽（不依赖 visible 占位）。
- `main.rs`：接 `video_win.on_to_audio()` → `video_to_audio()`；顺带修正切歌目的页
  `set_current_view(0)` + `refresh_view(0)`（音乐库，原版 switchVideoToAudio 的 navigate("library")），
  之前误设成了 1（收听排行）。
- 内嵌视频页 `#video-close` 与页头返回拆分：`close-video()` 结束会话回 MV 列表；
  页头返回 `video_back()` 改为保留会话并进入应用内小窗（原版 video-back 只 navigate("mv")）。

### 2) 字幕轨道 / 画面比例改真实下拉列表
- `video-stage.slint`：`StageSelectBox` 增加 `open` 态与高亮描边；新增 `sub-open` / `fit-open`
  展开态（`changed menu` 自动复位）；StagePanel 加透明吃点层防面板空白处穿透暂停。
- 字幕轨道：在面板内展开列表（`subtitle-tracks` 已含首项「关闭」+ 各内嵌/外挂轨，行高 30），
  点选调用现有 `select-subtitle(row.id)` 并收起；`panel-h` 随列表行数增高。
- 画面比例：展开 3 项（适应/铺满/拉伸）真实选项，点选调用新增 `set-fit(string)`；
  去掉原 `cycle-subtitle-track` / `cycle-fit` 点击循环回调。
- `main.rs`：新增 `video_set_fit`（校验 contain/cover/fill → update_video_preferences）；
  `app-window.slint` 接线 `video-set-fit(string)`。

### 3) 应用内切分页 / 返回自动小窗（原版 #video-mini-host）
- 新文件 `ui/video-mini.slint`（`AppVideoMini`，400×250，右下默认位于播放条上方 20px、右侧 22px）：
  画面（ImageFit.contain）+ 顶部渐变标题条（可拖动，`absolute-position + mouse` 求窗口坐标，
  夹取标题栏下/播放条上边界）+ 返回视频页 / 关闭按钮 + 底部播放/进度/时间/静音与
  `VolumePopover` 音量弹层（同内嵌页 hover 逻辑）。
- `app-window.slint`：新属性 `video-mini`、回调 `video-mini-restore()` / `video-mini-close()`、
  `close-video()`；根级绝对定位浮层（`if root.video-mini : AppVideoMini`）复用 `root.video-frame`
  与 `video-play-*` 状态，挂在歌曲菜单等弹层之前（不压右键菜单/模态）。
- `main.rs`：`video_enter_mini()`（不结束会话，`video_report_surface(400,250)` 按小窗尺寸出帧）、
  `video_mini_restore()`（清浮层 + 尺寸清零 + 回 view 10）、`video_mini_close()`（停会话回 MV）；
  `on_navigate` 离开 view 10 且会话存活时进小窗而非 video_stop；`video_back` 改走小窗；
  `video_stop` / `video_enter_embedded` / `video_small_window` 均清理 `video-mini`；
  `video_to_audio` 清小窗后回音乐库。

### 4) 小窗倍速下拉移到小窗外
- 新增 `VideoSpeedMenu`（独立无边框置顶 Window，104×200，固定深色配色）：
  PopupWindow 在桌面后端画在父窗内会被裁切，不能真正弹到小窗外。
- `video-window.slint`：删除窗内倍速浮层；`menu-open` 改 `in-out`，倍速钮改回调
  `toggle-speed-menu` / `close-speed-menu`；菜单开着时小窗铺一层透明 TouchArea，点小窗任意处先收起菜单。
- `main.rs`：打开时按小窗屏幕位置计算菜单坐标——默认贴小窗下方（窗口外，不遮画面）；
  下方超出屏幕改上方；上下都不行放宽到右侧/左侧外沿；夹取屏幕内。
  33ms 定时器同步收起：小窗隐藏 / 小窗被移动缩放 / 焦点切到别的应用（260ms 宽限，
  前景是菜单窗或小窗时不误判）；选中档位后 `video_set_speed` 并立即更新按钮标签。

### 5) MV 画质徽标位置
- `mv-page.slint`：`VideoMark` 从标题行内（标题两行之间悬空）移到「…」更多操作钮正下方
  （同中线，`x: card-width - 25px`、`y: coverH + 36px`）；绑定歌曲行在带徽标时右侧留 31px，
  避免长文案压到徽标。

### 验证
- `cargo check` / `cargo test --manifest-path slint-app/Cargo.toml --offline`：21 passed / 2 ignored。
- 真机截图（1322×862 主窗 / 460×276 小窗，`slint-test-data`）：
  `shots/fix7-mv.png`（HD 徽标在 … 下方）、`fix7-sub-drop.png`（字幕轨道列表）、
  `fix7-fit-drop.png`（画面比例 3 项列表，选项切换即时生效）、
  `fix7-back-mini.png`（内嵌页返回 → MV 页右下自动应用内小窗，标题条按钮贴右）、
  `fix7-small.png`（紧凑小窗）、`fix7-bound-small.png`（绑定 MV 小窗标题条含 music 切歌钮）、
  `fix7-small-15.png`（倍速菜单选 1.5× 后按钮更新；全桌面截图确认菜单弹在小窗下方窗口外，已清理）。
- 交互实测：拖动应用内小窗标题条位置生效、返回按钮回内嵌视频页、关闭按钮停会话回 MV 页；
  临时绑定测试后已删除 `mv_bindings` 测试行；按要求未写入 `声屿迁移验收.html`。

## 44. 验收清单 S021–S025 修复 + 下拉改浮层 + 音视频统一接管（2026-12-17 00:30–13:20，slint-migration）

### 1) 播放器设置持久化与运行时值保真
- `main.rs`：`update_video_preferences` 写回 `app_settings` 前先保留运行时音量/静音/倍速再序列化并推
  `preferences`（避免把运行中被 mpv 改掉的值回写成默认）。
- 补齐视频偏好回调：`video_toggle_subtitles`、`video_set_subtitle_size`、`video_cycle_subtitle_color`、
  `video_associate_subtitle`、`video_set_fit`、`video_set_cover` / `video_reset_cover`（自定义封面地址化 + 复位），
  `sync_video_pref_ui` 统一把偏好同步回界面属性。
- `app-window.slint` 新增属性：`now-has-mv`、`video-subtitles-on/size/color/fit/subtitle-current/can-associate-subtitle`；
  `player-bar.slint` 标题行支持 MV 小按钮（`icons/clapperboard.svg`，绝对定位排布、按可用宽收缩标题）。
- 播放条 `VolumePopover` 与 `video-window` / `video-mini` 音量滑杆加 `dragging`，只在按下拖动时改值，防 hover 误触。
- MV 列表时长：`refresh_mv` 中 `MvRow.meta` 改为 `duration_ms > 0 ? fmt_ms(...) : ""`。

### 2) 视频画面旋转与封面
- `crates/sonora-core/src/video/mod.rs`：`rotate` 只记 `self.state.rotation`，不再设 `video-rotate`（render API 不应用旋转）。
- `slint-app/src/video_shots.rs`：新增 `rotate_rgba`（90° 步进像素旋转）、`save_frame_cover`、`reset_custom_cover` 及旋转单测。
- `main.rs`：`video_frame_image(frame, rotation)` + `video_frame_key`（缓存键高 8 位存角度）。

### 3) 应用内小窗与离开视频页
- `video_enter_embedded` 清 `video_mini`；`video_enter_mini`（不结束会话、上报 400×250 surface）；
  `video_mini_restore` 回内嵌页；`video_mini_close` 结束会话回 MV；`video_back` 存活则进小窗；
  `video_close_video` 结束会话回 MV；`on_navigate` 离开 view 10 进应用内小窗。

### 4) 字幕/画面比例下拉改为独立浮层（不撑高面板）
- `video-stage.slint`：字幕轨道与画面比例列表从面板内部移到 `stage-box` 根层、面板之后的独立浮层
  （`sub-open` / `fit-open` + `sub-menu-x/y`、`fit-menu-x/y` 锚点 = 触发框 absolute-position − stage-box.absolute-position），
  全屏透明 `TouchArea` 点外部收起。
- `StagePanel` 恢复固定高度（字幕 348/300、主面板 274 等），`pad/gap/radius` 保留作浮层参数；
  新增 `StageCheck`、`StageSelectBox(open)`、`PanelButton`、`StageRange(lo/hi)`。
- 回调：`set-fit(string)`、`close-video()` 接口不变；删除 `cycle-fit` / `cycle-subtitle-track`。

### 5) 视频与歌曲统一接管（同一进度条 / 暂停键 / 切歌 / 拖动 / 音量）
- `main.rs`：`video_audio_resume: Mutex<Option<(String, bool)>>` 记住进入视频前的音频曲目与播放态；
  新增 `video_is_active`、`video_snapshot_live`、`video_claim_audio`、`video_audio_forget`、`video_release_audio`、
  `video_abort_audio`、`video_overlay_state(base)`（用视频状态合成 `Track{format:"VIDEO",...}` 覆盖播放条）、`video_step(direction)`。
- `mv_play` / `start_video_path` / `open_now_mv` 先停旧会话再 `video_claim_audio()`，失败回滚 `video_abort_audio()`；
  `video_stop(resume_audio: bool)` 结束时仅在原音频仍可恢复且未切到别的视频时 `Resume`。
- `tick` 用 `video_overlay_state` 覆盖 `state`；视频活跃时歌词区显示提示「视频字幕请在视频播放器中设置」。
- 播放条回调 `on_toggle / on_next / on_prev / on_seek / on_set_volume / on_hover_ratio / on_toggle_mute`
  视频活跃时全部转发视频控制；`on_toggle_favorite` 视频活跃时直接返回。
- `video_to_audio`：按视频当前位置（封顶 `duration - 20s`）与暂停态 `play_ids_at` 播放绑定歌曲并回音乐库；
  `play_ids` 拆为 `play_ids_at(ids, start_ms, playing)`；`open_now_mv` 以当前歌曲进度/暂停态起播绑定 MV。

### 验证与交付
- 调试版 `slint-app` 构建到 `src-tauri/target/debug/Sonora-Slint.exe`（13:20，晚于全部源码修改，已含本轮全部改动）。
- 清理开发临时截图 `shots/_dbg*.png`（直接删除，未进回收站）。
- 用户反馈界面已可见、后续人工测试交由用户；按要求未写入 `声屿迁移验收.html`。

## 45. 视频播放中手动播放其他歌曲冲突修复（2026-12-17 13:36–13:50，slint-migration）

### 问题
视频存活期间（内嵌页 / 应用内小窗 / 独立小窗同一会话）在音乐库手动点歌：
`video_claim_audio` 只发 Pause 未在内核登记 owner，`EngineCommand::Play` 照常起播音频；
视频未停，两路声音同时响；`tick` 的 `video_overlay_state` 仍用视频状态覆盖播放条，
播放条只控视频，歌曲既看不见也暂停不了，只能先手动关视频再暂停。

### 修复
- 新增 `video_kick_for_audio()`：视频存活时 `video_stop(false)` + `video_audio_forget()`
  （结束会话、隐藏独立小窗、清应用内小窗/内嵌标志、丢弃旧音频恢复上下文），
  极端仍在 view 10 时退回音乐库；其它页面保持不动。
- 新增 `video_yield_for_audio(target_id)`：手动播的正是视频绑定歌曲 → 走 `video_to_audio()`
  （等同关闭键左侧「切回对应歌曲」：延续视频进度与暂停态、回音乐库）；其它歌曲 → 先踢视频。
- 播放入口统一前置（瞬时生效）：`play_from`、`play_ids_at`（覆盖 `play_ids`、播放全部、随机、
  选中播放、曲库点歌、单实例打开媒体）开头调用 `video_yield_for_audio`。
- 拖入/转发新音频的后台扫描线程不再直接发 `EngineCommand::Play`：改写 `pending_audio_play`
  （`Arc<Mutex<Option<String>>>`），由 UI 线程 `tick` 在曲库重载后走 `play_from`（同样经过视频让位）。
- 播放控制统一：新增 `transport_toggle()` / `transport_step(dir)`，视频存活时控制视频、否则控制音频；
  底部播放条回调、托盘面板、兜底托盘、桌面歌词窗与全局快捷键全部改走这套
  （快捷键钩子线程经 `pending_transport` 投递给 `tick` 消费，不跨线程持 App）。
- 接收者调整：`tick` / `tick_open_files` / `open_media_paths` / `play_from` / `play_all` /
  `play_random` / `play_ids` / `play_ids_at` 改 `self: &Arc<Self>`。
- 保留反方向：从播放条打开 MV 仍先暂停歌曲，关闭视频按条件恢复原音频。

### 验证
- `SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（13:48:22 调试版更新）。
- 未再拉起 GUI 占用前台，交互验证交由用户手动测试；未写入 `声屿迁移验收.html`。

## 46. 验收清单 S026–S030 修复（2026-12-17 13:54–14:10，slint-migration）

### S026 专辑/歌手详情封面飞行（三处曲库页专辑/歌手网格 → 详情头图）
- 新增窗口级幽灵层（`app-window.slint`）：`ef-*` 属性 + 单浮点 `ef-t` 驱动（`animate ef-t` 340ms
  同款缓动，两拍写法：1ms 计时器开动画、360ms 计时器清除），`reduce-motion` 时跳过；
  圆角专辑两端 `radius-m`、歌手两端取宽度一半（正圆）；目标头图几何按 CollectionPage 布局算：
  页宽 = 窗口宽 −（`Theme.sidebar-w`+1），头图宽 = 专辑 `clamp(110,15%,200)` / 歌手 `clamp(140,16%,210)`，
  位置 = 侧栏右 + 28 内边距、`Theme.titlebar-h` + 46 返回行。
- 逐层带出点击卡片窗口坐标：`AlbumGrid.open(id,x,y,w,h)`（TouchArea 自身 `absolute-position/size`）、
  `ArtistList.open(id,x,y,w,h)`（头像 `av` 的 `absolute-position/size`，TouchArea 移到行内容之后避免前向引用）→
  `LibraryPage.open-collection(id,x,y,w,h)` → `AppWindow.open-collection(id,x,y,w,h)` →
  Rust `on_open_collection(|id, _, _, _, _|)`。三处 LibraryPage 接线先调 Rust 打开详情，再
  `start-entity-flight(...)` 读新的 `collection-kind/cover`。
- 其他入口（歌曲右键打开专辑/歌手、歌手页作品集点专辑等）直接走 Rust `open_collection`，不触发飞行。

### S027 歌单「全部播放」均衡条不刷新
- 根因：歌单（kind 0）可见列表是 `collection_display_rows`（前面多 4 条 hero 占位行），
  `sync_playing_rows` 只刷了逻辑行 `collection_rows`，可见行的 `playing` 一直停在旧值，切走重开才重建。
- 修复：`sync_playing_rows` 同时刷 `get_collection_display_rows()`。

### S028 添加歌曲弹窗加宽 + 遮罩模糊 + 可读
- `TrackPickPopup`：卡片 `min(880px, 宽−48)` × `min(680px, 高−48)`（原版 `#modal[data-kind=picker]` 880 宽），
  遮罩 `backdrop-blur: 9px` + 半透明底；正文左右内边距 24、搜索框 38 高；列表 `vertical-stretch: 1`
  （消除原来固定 380 高与总高溢出的挤压），专辑列宽 150→200；排序菜单锚点改
  `x: parent.width − 152px, y: 164px` 跟随新宽度。

### S029 勾选卡死 + 可取消/提交
- 根因：`toggle_track_pick` 首次锁 guard 一直持有到函数末尾（`drop(pick)` 只丢了引用），
  末尾再次 `track_pick.lock()` 自锁 → UI 线程死锁整进程卡死。
- 修复：首段修改包进独立块释放 guard，后续统计用局部 `(want, count)` 刷新计数 / 全选态 / 提交钮；
  取消与提交沿用 `close_track_picker`（提交后 `add_ids_to_playlist` 并关弹窗）。
- `open_track_picker` 改先 `invoke_show_pick_track()` 再 `set_pick_track_focus(+1)`，弹出后搜索框能拿到焦点。

### S030 搜索 / 歌名下拉不再误关弹窗
- 根因：`PopupWindow` 默认 `close-policy` 是 close-on-click（点任意处都关）：点搜索框 / 排序 /
  勾选框都被当作关闭弹窗（取消）。加 `close-policy: no-auto-close`，关闭只走遮罩 / × / 取消 / 提交。
- 搜索 `edited → query`、排序选单 `set-sort` 正常执行并保留弹窗。

### 验证
- 构建命令（注意 Skia 地址两斜杠）：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过，14:07:58 调试版更新。
- 未拉起 GUI 占用前台，交互验证交由用户；未写入 `声屿迁移验收.html`。

## 47. 验收清单 S031–S035 修复（2026-12-17 18:23–18:35，slint-migration）

### S031 选歌器滚动条统一自绘
- `TrackPickPopup` 列表 `ListView` 加 `vertical-scrollbar-policy: ScrollBarPolicy.always-off`（原生条深色下是白底），
  宽收 10px 留槽，右侧自绘 6px 圆角深色 thumb（点击/拖动映射 `content-y`，与队列抽屉/曲库同口径），
  仅当 `rows.length * 64px > visible-height` 时显示。

### S032–S034 歌单导出：对齐原版弹窗、保存路径与文件行为
- 歌单「导出」不再直接写 `<data>/exports/{名}.m3u8 + .txt` 并 `explorer` 打开目录；改为打开原版同款
  「导出歌单」弹窗（`ShareImagePopup` 复用，标题「导出歌单」，新增 `share-can-export-text` / `share-export-text`）。
- 入口：`export_playlist` → `open_share_playlist`（`PlaylistMenuCtl.export_file` 与歌单页导出按钮同入口）。
- 导出文本：`playlist_text_of` 逐字对齐原版 `playlist-export.js textOf`（`歌单：…` / `歌曲：N 首 · fmtTime` / 空行 /
  `NN. 歌名 — 歌手 · 专辑` / 空行 / `由 SONORA 声屿 生成`，LF、末尾无换行，缺省 未知歌曲/未知歌手）；
  `fmt_time_export` 对齐原版 `fmtTime`（m:ss / h:mm:ss）。
- 导出保存：文本走 `dialog_dirs::dialog(EXPORT_FILE).set_title("导出歌单").set_file_name("{base}.txt").add_filter("歌单导出", ["txt"])`；
  图片 PNG 同路径；成功后关弹窗、`notify("已导出到 …")`，**不再** `reveal_path` 自动打开资源管理器。
- `export_base_name`：安全化后去掉尾部 `.txt/.m3u8/.png/.jpg` 等，避免 `歌单.txt.txt` 双扩展名；无 m3u8 产物。

### S035 歌单分享图（预览 + 导出 + 水印）
- `share_image.rs` 新增 `render_playlist`（`ShareKind::Playlist` 不再走通用文本卡）：280 封面（可空回退首字）、
  38 粗标题、18 元信息、16px 简介折行≤3 行、分隔线、最多 80 行（偶数行浅底、序号强调色、歌名 18 / 歌手·专辑 15 / 时长右对齐 14）、
  超出尾部「还有 N 首，完整清单可导出文本」、水印；`ShareSpec` 增 `description` / `cover` 字段，`total_rows` 作歌单总数。
- `open_share_playlist`：按 `pl.track_ids` 解析实际曲目（空则提示「歌单还没有歌曲」）；封面优先级同原版
  `playlistCoverPath`（独立封面 > cover_track_id 对应曲 > 第一首有封面的曲）；`rows` 取前 80 首（subtitle=歌手 · 专辑，
  value=fmtTime）；`caption`=「N 首歌曲 · 总时长」；`share_text` 存 (默认文件名, 文本)。
- ShareImagePopup：新增 `can-export-text` + 「导出文本」按钮；主按钮文案改「导出图片」；水印开关实时重渲染预览
  （`refresh_share_preview` 已接 Skia 渲染），导出图片用当前水印态，导出成功/关闭时清空 `share_ctx` 与 `share_text`。
- 单测：`share_image::tests::playlist_share_renders_cover_rows_and_watermark`（1080×586、水印开关像素不同、标题亮像素）。

### 验证
- `cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（18:28:32 调试版更新）；
  `cargo test ... share_image` 2 passed / 0 failed。
- 未拉起 GUI 占用前台；未写入 `声屿迁移验收.html`。

## 48. 验收清单 S036–S040 修复（2026-12-17 19:05–19:30，slint-migration）

### S036 单曲收听分享：排版与输出内容对齐原版
- `share_image.rs`：`ShareKind::Track` 不再走旧文本卡，改 `render_track` 对齐原版 `playCountImageOf`：
  1080×980、居中「我的收听记录」18px、「420 封面（radius 26）· y=150」、歌名 44 粗 / 歌手 24（宽 −180 省略）、
  「我听了这首歌 N 次」56 粗强调色、可选 meta 18px、右下 12px 水印；背景渐变与 22px 圆角卡片同原版。
  新增 `draw_text_center`；`ShareSpec` 增 `play_count` / `meta` 字段。
- `open_share_track`：标题「分享收听次数」、默认名 `<歌名>-收听次数.png`、无文本导出；仅带封面、歌名、歌手、播放次数。
- 顺手修正收听排行分享：`open_share_ranking` 不再先截断前 24 首（此前导致溢出提示永不出现），渲染层仍只画前 24 名，
  高度按原版不额外加 30px；导出对话框标题改通用「导出分享图」；单测新增
  `track_share_matches_play_count_layout`（1080×980、水印开关像素不同、标题/次数行亮像素）。

### S037 / S038 编辑歌单：名称 + 简介 + 标签，720 模态 + 背景模糊
- 新增 `PlaylistEditDialog`（`dialog-popups.slint`）：宽 `min(720px, 窗宽−48)`、高度随内容、
  header 60px（15px/600 标题 + ×）、body 24 内边距；歌单名称 38px 单行、歌单简介 96px 多行
  （`TextInput single-line:false`）、歌单标签单行（占位「用逗号分隔，最多 10 个」）、
  `.path-error` 同款错误条、右下「取消 / 保存」；遮罩 `backdrop-blur: 9px`。
- `Sheet` 与 `ShareImagePopup` 遮罩也补回 `backdrop-blur: 9px`（原版 `#modal-mask` 模糊）。
- 歌单详情页 `edit-playlist`（square-pen）改为打开该弹窗，填当前 name/description/tags（中文逗号连接）；
  Rust `on_playlist_edit_submit` 校验对齐原版 `edit_playlist`：名称必填、名称 ≤100、简介 ≤2000、
  标签按 `[,，]` 拆分去空去重、最多 10 个且各 ≤30 字，失败回显 `.path-error` 同款文案；
  保存写 `upsert_playlist`（description/tags 持久化）后 `load_playlists` + `open_playlist` 刷新详情并提示「歌单已保存」。
- 详情 Hero（见 S039 新 `PlaylistPage`）显示简介（空则「添加歌单简介」，智能歌单显示规则描述 + 自动同步说明）
  与标签徽标（FlexboxLayout 换行）；`open_playlist` 写 `collection-description` / `collection-tags` / `collection-smart`。
- 侧栏右键「重命名歌单」仍走原单行 prompt，不受影响。

### S039 / S040 歌单详情页按原版重做布局 + 排序下拉 + 返回/定位闪烁
- 新增 `ui/playlist-page.slint`（view 9 且 kind==0 时替换旧 CollectionPage 歌单分支）：
  - 固定顶行 46px：左上返回按钮（`arrow-left`，悬停提示「返回音乐库」常驻实例显隐）；
  - 滚动区：Hero（168 封面/换封面角标、kind 标签、27 标题、元信息、简介、标签、播放全部/添加歌曲/导出/编辑）
    → 吸顶歌曲工具条（「歌曲」16px + 数量/搜索时「匹配 / 总数」；右侧依次 搜索框、排序下拉、定位按钮）
    → 曲目列表；Hero 高度由布局 `preferred-height` 绑定 `hero-h`，工具条 `y = max(0, hero-h + scroll-y)` 吸顶，
    简介/标签区块常驻实例避免条件子树延迟布局得 0 高。
  - `TrackTable` 增 `leading-space`：前导 4 条占位行平分动态高度（Hero + 54px 工具条），
    `total-h` / `bring-row` 同步按 `leading-space` 计算，其它页面保持 0 默认值不变。
  - 排序下拉：`SortRow` 五项（歌单顺序 / 歌名 / 歌手 / 专辑 / 时长）页面根层独立浮层，锚点取
    `sort-btn.absolute-position` 差值、全屏透明层点外部收起；切歌单 `page-key` 变化自动收起。
  - AppWindow 接入 `PlaylistPage`：新根属性 `collection-description / collection-tags / collection-smart /
    playlist-total-count / collection-query / playlist-sort`、回调 `collection-sort(int)`；
    `CollectionPage` 补 `flash-row/flash-on` 透传。
- Rust：`playlist_query` / `playlist_sort` 状态 + `playlist_rows`（`listing::matches` 过滤、
  `pinyin_cmp` 歌名/歌手/专辑排序、`duration_ms` 时长排序、歌单顺序保持原序）+ `apply_playlist_models` +
  `refresh_playlist_view`；`open_playlist` 切到其它歌单时重置搜索与排序，同歌单刷新保留；
  `on_collection_search` / `on_collection_sort` 重算可见行（替换 display/rows 模型触发回顶）。
- 定位当前歌曲：修复 `flash-row` 从未赋值导致完全无闪烁的问题；新增 `flash_row_pulses`：
  180ms 淡入 / 180ms 淡出连闪两次（对齐原版 `locate-flash` 两下脉冲），行底色改 `Theme.bg-active`；
  歌单页区分「当前歌曲被搜索词过滤，清除搜索后可定位」与「当前歌曲不在此歌单中」，曲库/我喜欢/最近播放共用同一条路径。
- 歌单页空态标题/提示补上（「没有匹配的歌曲」/「歌单还是空的」+ 添加提示）。

### 验证
- `SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（19:25 调试版 exe 更新）。
- `cargo test --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target`：23 passed / 0 failed / 2 ignored。
- 单曲分享图渲染样张目检通过（排版/文字/次数行/水印正常）。
- 未拉起 GUI 占用前台；未写入 `声屿迁移验收.html`。

### 验收追加反馈：歌单简介靠左 + 听歌页 hover 穿透误弹音量弹层
- 歌单简介居中：`playlist-page.slint` 中 `desc-view`/`desc-text` 未写 x，宽窗口下列宽 > 650px 时
  Slint 把 650px 宽的 `Text` 在 `Flickable` 内居中，简介跑到列中间。显式 `x: 0px; y: 0px`，贴左折行。
- 听歌页误弹音量弹层：普通播放页（listening page）整页覆盖但空白处无命中元素，指针穿透到下层
  AppWindow 的 `PlayerBar`。听歌页「播放模式」按钮（W-216..W-184, H-54..H-22）与下层播放条音量
  图标（BarIcon 34px，W-221..W-187, H-50..H-16）大面积重叠且左下漏出 5~6px；悬浮在漏出点会
  hover 到下层 `vol-icon` → `bar-volume-open` → 弹出 AppWindow 级 `VolumePopover`（用户截图里
  位置偏右、在底栏之外的那个）。覆盖全屏（cover-fullscreen）下没有。
- 修复：`ListeningPage` 最底层加整页 `TouchArea` 吸收层（声明在 `WindowMoveArea` 前，仍在播放条
  之上），空白处不再穿透命中下层 PlayerBar；上层控件与窗口拖动照常优先。
- 22:44 重新编译通过（`file://D:/...` 两斜杠）；用户当时运行中的旧实例需重启才生效。
- 透明模式（主窗壁纸）条带感为可选项，本轮未动；`声屿迁移验收.html` 未写入。

### 验收追加：歌单页壁纸透明适配 + 播放全部按钮宽
- 壁纸透明（随心换 / 导入动态壁纸）下歌单页吸顶工具条原用 `background: Theme.bg` 实色，
  横贯内容区形成黑条，与其它页面直接透壁纸不一致（原版 `has-video-background` 下
  `.playlist-song-toolbar { background: transparent }`）。`PlaylistPage` 增 `wallpaper-on`，
  AppWindow 传 `root.wallpaper-frame.width > 0`，工具条背景改 `wallpaper-on ? transparent : Theme.bg`。
- 「播放全部」显「▶ …」：带 glyph 的 GhostButton 在按钮行里文字 preferred 宽算不出，被压成
  只有图标宽。`playlist-page.slint` 与 `collection-page.slint` 两处带 glyph 的播放全部
  统一补 `width: 106px`（原版胶囊同宽）。
- 22:57 重新编译通过；未拉 GUI（用户自行验收）；未写入 `声屿迁移验收.html`。

### S041–S050 歌单组验收修复（23:18）
- S041–S043（返回键/提示、工具条位置与吸顶、搜索保留、定位两次脉冲、播放即刷）沿用 §48 已落地实现，本轮核对无缺口。
- S044 封面：`open_playlist`/侧栏封面改走 `playlist_cover_source`（独立封面 > cover_track_id > 首张有封面曲目，
  对齐原版 playlistCoverPath，Hero 取 320 档）；顶部整张封面可点（原只角标）打开新 `PlaylistCoverDialog`
  （当前封面 + 歌单内带封面曲目候选 ≤24 点选即存 + 选择本地图片…），侧栏歌单右键菜单加「更换歌单封面…」；
  `set_playlist_cover_from_track` 统一「用作歌单封面」/弹层选择（写 cover_track_id、清 cover_path、刷新侧栏+打开中的详情）。
- S045/S046 排序：TrackTable 增 `reorderable` + 行尾拖动手柄（悬停/焦点行显）+ 拖动落点预览（源行半透明、目标行顶 2px 高亮线，
  `drop-index` 按窗口坐标抵消滚动与 Hero 占位）→ `reorder(from,to)` → Rust `reorder_current_playlist`；右键上移/下移显示条件
  改 `SongMenuCtl.can-reorder`（普通歌单 + 无搜索 + 排序=歌单顺序），智能歌单不提供且后端拒绝（对齐原版 reorderable 规则）。
- S047 智能歌单入口：侧栏「我的歌单 +」改为点击弹小菜单「新建歌单 / 新建智能歌单」（原版 showContextMenu），后者接回已有
  SmartPlaylistPopup 创建流程。
- S048 歌单切换封面飞行：侧栏歌单缩略图（窗口坐标）→ PlaylistPage Hero 168px 封面，260ms 曲线动画（`pf-*` 状态 +
  1ms 启动/280ms 收尾 Timer），飞行期隐藏真实 Hero 封面（`cover-hidden`），减少动态效果时跳过。
- S049 行封面：TrackTable 增 `cover-size`（默认 40px，歌单页 44px = 原版 `.pt-cover`）；歌单详情行模型走 320 档缩略图
  （原版 artwork 也取 320 档，96 档放大发糊）；Hero 封面 320 档。
- S050 高亮残留：离开歌单页（navigate view != 9）时 `load_playlists` 清侧栏歌单 active 高亮；换歌单 `collection-key` 变化清
  `list-cursor`；双击行开播与键盘 Enter 开播前 `focus-release/clear-list-focus`（只保留 row.playing 真实播放标记）。
- 验证：`cargo build` 通过（exe 23:18:59）；`cargo test` 23 passed / 0 failed / 2 ignored；未拉 GUI，用户自行验收；
  未写入 `声屿迁移验收.html`。

## 52. S041–S050 验收通过后的追加修复（2026-12-18 00:18）

用户确认 S041–S050 其余项全部通过，追加三项：

### 歌单右键菜单（根因：回调接错 + PopupWindow 形态）
- 根因：`Sidebar.playlist-menu(id)` → AppWindow `playlist-menu(id)` 回调，但 Rust 侧把处理函数
  注册在从未被调用的全局 `PlaylistMenuCtl.open(id)` 上（`ui.global::<PlaylistMenuCtl>().on_open`），
  `ui.on_playlist_menu` 从未接线 → 侧栏右键无任何反应。而歌单详情页封面（原版 `coverButton`
  的 `oncontextmenu` → `playlistMenu`）也没绑右键。
- 修法：`playlist-menu.slint` 改普通 Rectangle 页内浮层（同 SongMenu：不用 PopupWindow，免得
  坐标快照 / hover 独立 ItemTree / 点菜单项后不收起把后面弹层压住）；`PlaylistMenuCtl` 增
  `menu-open` 显隐、去掉 `open` 回调；app-window 根层加全窗透明命中层（左键收起，右键/中键
  reject 穿透可右键另一条歌单直接换目标重弹）+ `if PlaylistMenuCtl.menu-open : PlaylistMenu`；
  每个菜单项先 `menu-open=false` 再调动作。
- 接线：Rust 处理器改注册 `ui.on_playlist_menu(...)` 并 `menu.set_menu_open(true)`（删
  `invoke_show_playlist_menu` / `show-playlist-menu`）。触发改右键按下（同歌曲菜单）；
  `PlaylistPage` 增 `playlist-id` + `menu(string)` 回调，Hero 封面 `cover-ta` 右键触发，
  AppWindow `menu(id) => root.playlist-menu(id)`、`playlist-id: root.collection-key`。
  菜单项：重命名歌单… / 更换歌单封面… / 导出歌单… /（智能：刷新智能歌单 | 普通：清空歌单…）/ 删除歌单…。

### 歌单 Hero 高度有界（长简介 / 多标签不再把操作按钮挤下去）
- `PlaylistPage` 简介最大高度 120px → 54px（3 行，仍可框内滚动）；标签由 FlexboxLayout 换行改
  单行 `HorizontalLayout` + 21px 高 `clip` 容器；Rust `open_playlist` 最多展示 6 个标签，超出
  追加 `+N` 徽标。Hero 最大高度从「无界」收敛到 ≈ 3 行简介 + 1 行标签，按钮组位置恒定可见。

### 清晰度对齐原版
- 实测（截图 vs 320 缩略图逐像素梯度）：Hero 封面渲染与 320 档一致（原版 `coverSrc(path,320)` 同档），
  封面并非低清源。观感「糊」的主因是壁纸层：原版 scene 用 WebGL canvas 按窗口×DPR(≤1.5) 渲染、
  视频壁纸用原生 `<video>` 按源分辨率铺满；Slint 版 `wallpaper.rs` 解码上限写死 1280（4K→720p），
  再被 `image-fit: cover` 铺到 1322×862 放大约 1.2 倍；且暗色壁纸以 0.38 不透明度叠在 #141414 上
  （等效 62% 暗幕），比原版 rgba(6,6,9,.30–.46) 暗幕更暗更灰。
- 修法：`wallpaper.rs` `decode/start` 增 `limit` 参数，tick 按 `窗口物理长边 × 1.25` 计算并
  clamp 到 1280–2560（模糊强度 >15 仍用 800 省 CPU）；静态图缩略至少 1920。app-window 暗色壁纸
  opacity 0.38 → 0.56（对齐原版暗幕亮度）。文字抗锯齿 WebView2(ClearType) vs Slint Skia 灰度
  的差异属渲染器层，无法应用内改。
- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml
  --offline --target-dir src-tauri/target` 通过（exe 00:15）；`cargo test` 23 passed / 0 failed / 2 ignored；
  未拉 GUI（用户自行重启验收）；未写入 `声屿迁移验收.html`。

## 53. 验收清单 S051–S060 修复（2026-12-18 00:51）

### S051 播放栏封面与歌名清晰度
- 根因：`now-cover` 直接 `Image::load_from_path` 原图（常见 480–3000px）给 52px 播放条封面，Slint Skia 只有
  `FilterMode::Linear`（无 mipmap），二十倍降采样发虚/锯齿；原版播放栏虽也用原图但由 Chromium 高质量缩放。
  歌名 `font-weight: 600` 在 Skia 灰度抗锯齿下小字发糊，原版 `#np-title` 仅 `font-size:13px` 字重继承 400。
- 修法：`AppWindow` 增 `now-bar-cover`，Rust tick 换曲时 `cover_sized_for(path, 96)`（96 档缩略图，52px 约 1:1），
  PlayerBar 改绑它（`now-cover` 原图仍留给听歌页大图）；歌名 `font-weight: 400`，歌手 11→12px（原版 features.css）。

### S052 窄窗播放条右侧按钮
- 原版 `@media(max-width:1100px)`：`.np-extras .icon-btn` 34→30、gap 6→3、`.np-info` gap 10→6，三列 grid 1fr auto 1fr。
- Slint 原为左右列固定 300px、按钮 34px/间距 6，窄窗会把中间控制组挤扁、右侧溢出。
- 修法：AppWindow 增 `window-compact` / `window-w`，由 `on_winit_window_event(Resized)` 以逻辑宽换算写回（不在
  .slint 读 root.width，否则形成布局绑定环）；PlayerBar 增 `compact` / `avail-w`，左右列等宽 `(avail-w-50-144)/2`、
  中间 144px 固定居中、`BarIcon.narrow` 30px、右列 gap 3px（原版阈值 1100px）。

### S053 / S054 返回历史（点击歌手、来源页与分页恢复）
- 根因：`open_collection` 直接覆盖当前详情页，返回按钮固定 `navigate(0)`，不记得来源页；歌手页→专辑卡等二级
  详情也只回音乐库。原版 `collections.js`：`enter()` 把来源（view + 当前 entity + 列表/页签状态）压入 `history`，
  `goBack()` 弹栈：上一项是实体页则 `remember=false` 重进并恢复页签，否则 `navigate(previous.view || "library")`。
- 修法：`App` 增 `current_collection` + `entity_history: Vec<EntityReturn>`（`View(i32)` / `Playlist{id,query,sort}` /
  `Collection{id,tab}`）与 `location_now`；`open_collection_from(id, remember, restore_tab)` 在成功打开前入栈
  （已在同一详情页直接 return，不重复入栈 → S053 不叠历史），重置歌手页签可恢复；`collection_back()` 弹栈并分发
  （Collection→`open_collection_from(false, tab)`、Playlist→`open_playlist` 后写回搜索词/排序并刷新、View→`navigate_view`）；
  `open_playlist` / `navigate_view(view≠9)` 清空历史与 `current_collection`；`on_navigate` 抽成 `navigate_view` 复用。
  AppWindow 增 `collection-back` 回调，CollectionPage `back()` 改调它；PlaylistPage 返回仍回音乐库。

### S055 播放模式图标与队列实际行为
- 核心引擎 `audio/engine/playlist.rs` 已实现四种模式（顺序到末尾停、列表循环回卷、单曲循环自动重播/手动切歌、随机按
  occurrence 抽签+历史回退），与原版 MODES 顺序一致，已有引擎单测；补播放条模式图标悬停提示当前模式名
  （`mode-tip: root.mode-text`，同原版 title/aria-label），队列面板标题栏继续显示同一模式文案。

### S056 / S057 音量图标与弹层
- 根因：播放条左键点音量图标直连 `toggle-mute()`（误触改音量），与音量图标重叠的弹层 hover-catcher 点击也切静音；
  弹层 y 相对「播放条顶 -14px」（离图标顶实际约 53px），hover 延伸够不到图标，需多移动一段距离。
- 修法：左键=切换 `vol-pinned`（固定展开，原版 .volume-open），右键=静音；`VolumePopover.hover-catcher` 去掉点击静音；
  弹层 x/y 改按 `PlayerBar.volume-abs-x/volume-abs-y`（vol-icon 的窗口绝对坐标）定位，底部紧贴图标上方 14px
  （原版 `bottom: calc(100% + 14px)`），hover-catcher 下延 40px 连续覆盖间隙与图标；固定展开时挂全窗透明层，
  点窗外取消固定并收起（点在音量图标上 reject 放行，可再次点击切换），打开更多菜单同步复位 `vol-pinned`。

### S058 音量滑杆手感与平滑过渡
- Rust：`ui.on_set_volume` 只写 `volume_target` 原子量，常驻 16ms 线程按 0.35 系数逼近目标并下发 `SetVolume`
  （新目标先从引擎实时音量起步避免取消静音后跳变；步进<0.003 直接落定），视频音量路径不变；目标==当前不发命令。
- Slint `VolumePopover`：滑块 14→16px，悬停/按下时 26px 柔光晕（opacity 0.18）；`shown-volume` 120ms ease-out
  补间驱动填充/滑块/百分比文字；拖动区 `mouse-cursor: row-resize`。

### S059 收藏按钮动效
- 原版 `.favorite-btn.is-favorite { animation: favorite-feedback 140ms ease-out }`（50% scale 1.2）。
- `BarIcon` 增 `pop-anim` + `pop-boost`/`pop-k`（float 不可直接动画 percent，改用 float×100%），内层 Rectangle
  承载 `transform-scale-x/y`（组件根元素不支持 transform）与 `transform-origin`；active 由 false→true 时
  pop-k 1.0→1.2（70ms）→ Timer 70ms 回落（尊重 reduce-motion）；仅播放条收藏图标开 `pop-anim: true`。

### S060 桌面歌词开关
- 根因：`on_toggle_desktop_lyrics` 用独立布尔 `desktop_shown` 决定 show/hide，窗口被外部关闭/隐藏后状态错位会出现
  「有时点得动、有时没反应」；且开关未持久化 `desktop_lyrics.enabled`，重启状态不一致。
- 修法：切换时以 `window.window().is_visible()` 真实可见性为准，show/hide 后再回读同步 `desktop_shown` 与 UI；
  切换、设置页 `set_desktop_lyrics`、桌面歌词窗内关闭按钮都持久化 `desktop_lyrics.enabled`；启动时按该值恢复窗口
  （含穿透样式重套），与桌面歌词窗内状态一致。

- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml
  --offline --target-dir src-tauri/target` 通过（exe 00:51，无绑定环警告）；`cargo test` 23 passed / 0 failed / 2 ignored。
  未拉 GUI（用户重启验收）；未写入 `声屿迁移验收.html`。

## 54. S051–S060 复验反馈修复（2026-12-18 13:20）

### S051 播放条歌名/歌手消失
- 根因：S052 给播放条左列 `HorizontalLayout` 加的 `alignment: start` 关闭了子项横向拉伸，
  左侧 `VerticalLayout` 收缩到由 `title-text.width`（引用 `parent.width`）决定的宽度→自引用成 0，
  封面固定 52px 仍在、标题/歌手文字宽度 0 消失。去掉左列 `alignment: start`（恢复 S052 前行为），
  右列仍保留 `alignment: end`。

### 列表/歌单封面发糊
- 根因：Skia 渲染器 `draw_image_impl` 只有 `FilterMode::Linear`（无 mipmap），96 档缩略图
  直接画到 40px（2.4x 降采样）会丢高频；播放条 52px（1.85x）因此显得更清晰。原版由 Chromium
  做高质量降采样。
- 修法：`App` 增 `cover_display_for(path, display_px)`：按显示物理像素（逻辑 × 窗口 scale，
  取整）选 96/320 档源，用 `image` 的 Lanczos3 预缩放居中裁方后 `Image::from_rgba8`，按
  `source@target` 缓存；Skia 侧 1:1 绘制不再重采样。列表行 40 / 歌单行 44 / 侧栏歌单头像 26 /
  专辑格与详情头图 168 / 歌手头像 54 / 歌手页作品集 84 / 封面弹层当前 84、候选 68 / 播放条 52
  全部切到该入口。

### S053 / S054 详情页返回按钮无效
- 根因：`navigate_view()` 只 `refresh_view(view)`，没有 `set_current_view(view)`；.slint 侧栏
  点击原本先改 `root.current-view` 再调用，而返回历史直接调 Rust 的 `navigate_view`，视图号
  停在 9 无变化。`navigate_view` 开头补 `set_current_view(view)`。
- 同时补全 S051 复验中发现的回归：`open_playlist` 清历史是主动进入语义，从返回历史恢复歌单
  仍正常（恢复搜索词/排序后 `refresh_playlist_view`）。

### S055 进度条悬停气泡两端不可达 + 被队列抽屉压住
- 根因：`SeekBar.bubble-x` clamp 到 `[0, width-130]`，标记 `bubble-x + 65` → 轨道左右各 65px
  内标记/气泡不动（时间仍更新）；气泡绘制在 PlayerBar 内部，层级低于后来声明的 `qp` 队列抽屉。
- 修法：`bubble-x = clamp(0, width, mouse-x) - 65px`，标记随鼠标到两端（气泡允许半宽溢出轨道，
  刚好落在播放条左右留白内）；气泡从 `SeekBar` 移到 `AppWindow` 根层、声明在 `qp` 之后
  （`pb.seek-hovered / seek-tip-x / seek-tip-y` 透出 `SeekBar.absolute-position` 与 hover 状态）。

### S056 音量图标右键失效
- 根因：`VolumePopover` 的 `hover-catcher` 向下延伸 40px，而弹层底只在图标顶上方 14px →
  盖住图标上方 26px，透明 TouchArea 吞掉图标左/右键。缩短为 `root.height + 15px`（只桥接
  14px 间隙，仅压住图标顶 1px 内）。

### S057 音量弹层手感对齐原版
- 拖动命中区由整弹层宽 64px 收窄为轨道附近 24px（原版 input 窄条），光标
  `row-resize`（上下双箭头）改回原版 `pointer`；静音文字按钮同样 pointer。
- 按住滑块圆点拖动时记录 `grab-offset` 相对移动（不瞬跳），点轨道空白才直接跳到该位置；
  松开清空偏移。

- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path
  slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（exe 13:19）；
  `cargo test` 23 passed / 0 failed / 2 ignored。未拉 GUI（用户自行重启验收）；未写入
  `声屿迁移验收.html`。

## 55. 验收清单 S061–S070（桌面歌词专项）修复（2026-12-18 14:12）

### S061 桌面歌词开关与上次播放记忆
- 启动恢复：之前 `EngineCommand::RestoreSession` 被 `SONORA_SLINT_RESUME` 环境变量门住（开发注释），
  重启后直接空状态。现与 Tauri 原版一致无条件发送，恢复上次曲目 / 队列 / 进度 / 模式（暂停态）。
- 开关自愈：`tick` 用桌面歌词窗真实 `is_visible()` 对账 `desktop_shown` 与主窗 `desktop-lyrics-on`；
  显示/隐藏/关闭时调用 `reset-hover()` 清工具条 hover 计数；设置页开关与播放条/歌词窗共用
  `desktop_lyrics.enabled` 持久化。

### S062 逐字渐变丝滑度
- 根因：旧实现 100ms tick 读引擎 250ms 快照的 `state.position_ms`，按整字一次性切换
  `sung-text/unsung-text`，帧率低且按字符量化。
- 修法：`update_desktop_lyrics(position, playing, title)` 挂到 16ms 音频帧定时器（与听歌页歌词同一时钟），
  用 `line_words`（原生 word_lines 优先 / 权重模拟）计算当前字 smoothstep 进度，按权重累计成
  `sung-progress` 0..1；Slint 端双层文本：未唱底色 + 整行同渐变覆盖层按 `line-width * progress`
  水平裁切（亚像素平滑，不逐字跳变）。整行高亮/关闭逐字渐变时进度直接 1。

### S063 字体清晰度
- `DesktopLyrics` 根窗口补 `default-font-family: "Segoe UI, Microsoft YaHei UI, Microsoft YaHei, sans-serif"`
  （原版 desktop-lyrics.css 同款 fallback 链，之前未设导致 CJK 落到默认回退字形）；
  描边 8 向副本偏移从 1×线宽改 0.5×线宽模拟 `-webkit-text-stroke` 居中描边；`shadow` 开关用 1px 下移
  深色副本近似原版 `0 1px 2px #000a`。

### S064 长行末尾滚出
- 横向歌词改为 `measure-line.preferred-width` 测量整行宽度；外层 clip 视口，内层宽度
  `max(view, line-w)`，`offset-x = clamp(0, line-w-view, line-w*progress - view*0.45)` 随进度平滑
  左移；短行仍居中。至进度 1 时 offset = line-w - view，末尾字完整入镜。

### S065 左侧按钮唤起主窗 / 全屏播放页
- 点击失效根因同 S066 工具条重建；另 `show_main` 改为 show + 取消最小化 + `set_listening(true)`
  后 `SetForegroundWindow` 置前，一次点击进入全屏听歌页。

### S066 工具组闪烁 / 丢焦点 / 点击落空
- 根因：① 工具条用 `if root.hovered : HorizontalLayout` 条件实例化，状态一变整组重建；
  ② 外层 `hover-ta` 与按钮子 TouchArea 重叠，指针移到按钮时 `hover-ta.has-hover` 丢失 → 260ms
  后收工具条 → 重建循环；按下鼠标 Slint 也会清 hover。
- 修法：工具条与右下角手柄常驻实例化，仅 `visible: root.hovered`；`DLButton` 暴露
  `hovered = ta.has-hover || ta.pressed` 并用全局 `DLHoverState.count` 计数；根 `hot` 汇总
  `body-hot || count>0 || grip-hot`，任一命中即保持展开并取消收起计时；新增 `reset-hover()`。

### S067 上下首切歌规则
- 引擎 `manual_prev` 与原版 Tauri 共用 sonora-core 同一规则：当前播放位置 > 3s 时回到本曲开头，
  ≤3s 时切上一首（随机模式走历史回退）；`manual_next` 走当前模式下一首。工具条点击不可靠是
  S066 的重建问题，已随工具条常驻修复。

### S068 播放/暂停及其余控件单击响应
- 同上：按钮不再随 hover 重建、按下不丢 hover/pressed 状态，单击即响应；`toggle_play`、双语、
  样式、穿透、锁定、关闭均走独立回调。

### S069 点击穿透真实生效
- 根因：① `native_win::style_bit` 只加 `WS_EX_TRANSPARENT`，Windows 对非分层窗口无效，必须
  `WS_EX_TRANSPARENT | WS_EX_LAYERED`（winit 同口径）并 `SetWindowPos(SWP_FRAMECHANGED)`；
  ② 主窗设置页 `on_toggle_desktop_click_through` 之前只写设置/UI，没调桌面窗与原生样式。
- 修法：`style_bit` 同时增删两位并刷新窗口；抽出 `App::toggle_desktop_click_through_now`
  统一「设置页 / 歌词工具条 / 样式小窗」三个入口，落盘 + 桌面窗属性 + 原生样式 + 唤醒线程。
  工具条悬停唤醒（`start_lyrics_wake`）临时摘掉穿透，移出后重新穿透。

### S070 桌面歌词独立样式小窗
- 新增 `slint-app/ui/desktop-style.slint`（380×728 独立无边框窗口，由 app-window 导出）：
  预览、方向横/竖、字号 ±、宽度 ±、双语、5 个预设配色、已唱样式三色渐变/纯色、已唱三色、
  渐变方向、未唱/译文/描边三色、译文跟随渐变、描边粗细、文字阴影、锁定位置、点击穿透、
  恢复默认配色；修改实时保存并同步歌词窗与设置页。
- `App` 增 `desktop_style: Mutex<Option<DesktopLyricsStyle>>` 与 `push_desktop_style_window()`；
  `save_desktop_style`/`adjust_desktop_font`/布局/宽度/锁定/穿透/双语全部推送刷新。
- 歌词工具条「样式」按钮（`desktop.on_open_style`）改为显示该小窗并居中+置前，不再跳主窗设置页；
  `cycle_desktop_layout` 之前只落盘不刷新歌词窗，统一走 `save_desktop_style` 立即应用并同步尺寸。

- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path
  slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（exe 14:11）；
  `cargo test` 23 passed / 0 failed / 2 ignored。未拉 GUI（用户自行重启验收）；未写入
  `声屿迁移验收.html`。

## 56. 验收清单 S071–S075（更多操作 / 桌面歌词 / 播放工具）修复（2026-12-18）

### S071 竖向桌面歌词工具条溢出
- `DLButton` / `DLSeparator` 新增 `box-height`：横向仍 27px（按钮视觉 25×25 居中），竖向两行
  各 25px；竖向模式把九个按钮拆成两行（house + 分隔 + prev/play/next；languages/style/
  through/lock/close），两行水平居中于 `x:3, width:parent.width-6, height:50`，最右 × 不再被裁。
- 竖向 `WindowMoveArea` 改成原版 padding：x10 / y54 / 宽 `w-20` / 高 `h-63`；`changed layout-mode`
  清 `DLHoverState.count`，避免横竖切换时 hover 计数残留；S065–S070 的常驻工具条 hover 口径不变。

### S072 更多操作浮层形态与位置
- `PlayerMoreMenu` 按原版 `floating-panel.js` / `compact-ui.css` 重写：新增 `FpHeader`（返回箭头 +
  14px/600 标题 + × 关闭，底 1px 分隔）、`FpDivider`（原版 `<hr>` 的 8px 上下 margin）、
  `FpAction`（42px 高 / 10px 圆角 / 18px 图标 / 13px 标题 / 10px detail）；宽度 360px
  （窄窗 340px），圆角 14px、层级与投影按原版。
- 根菜单恢复原版文案与顺序：播放工具「循环 · 速度 · 定时」、声音与输出「设备 · 均衡器」、
  歌词「校准 · 来源 · 桌面歌词」、歌曲与文件「封面 · 文件位置」、评分…、`hr`、后台控制
  「托盘 · 快捷键」；子页标题分别为播放工具 / 歌词 / 歌曲与文件 / 歌曲评分，header 的 back
  返回根菜单（不再用底部「返回」行长条）。歌词页保留 Slint 独有的「歌词面板」入口避免回归。
- 播放条与听歌页都按 `showFloating` 的公式重新锚定：取「更多」按钮在窗口中的绝对矩形，
  右缘对齐按钮右缘、按钮上方 10px（听歌页因按钮在顶栏则放下方 10px），两侧/上下各留 12px
  边界钳制；`PlayerBar` 暴露 `more-abs-x/y/w/h`，`ListeningPage` 按顶栏布局算 `np-more-x/y`。
- 区分 `action`（普通动作，执行后关闭）与 `tool-action`（工具动作，保持浮层打开），另加
  `close()`；打开时发 `menu-reset` 清掉上次错误回显。

### S073 播放工具分页
- 原来的平铺速度/睡眠/AB + 底部返回长条改为四 tab 分页「循环 / 速度 / 定时 / 定位」：
  `.floating-tabs` 4 列、透明底 + 选中 `bg-active` + `Theme.primary` 文字，切页不触发 action。
- 每页按原版 `.playback-tool-page` 纵向 gap：循环页 = output 摘要 +「标 A / 标 B 并循环 / 清除」+
  A/B 输入与「应用区间」；速度页 = 0.75/1/1.25/1.5/2× 预设 + 倍率输入；定时页见 S075；
  定位页见 S074；每页底部统一错误行与「声音与输出 / 后台控制设置」直达按钮。
- 新增 `FpButton` / `FpInput` / `FpOutput` / `FpSelect` 复刻原版 `.btn` / input/select / output
  的字号、35px 高、10px 圆角与 6% accent 底色。

### S074 定位工具
- 定位页输入框默认 `fmtTime(position_ms)`、placeholder `1:23.5`，回车或「跳转」触发；
  说明文案与原版一致。Rust 新增 `parse_playback_time`（与 web `playback-time.js` 同正则：
  `秒 / 分:秒 / 时:分:秒`，秒段可带 1–3 位小数，超 JS 安全整数按无效），超曲长或格式非法
  在面板底部回显「请输入曲长以内的秒数或 分:秒，可含小数」；成功走 experience `seek`。

### S075 定时工具
- 停止条件下拉（自绘四行：关闭 / 倒计时 / 播完当前条目 / 播完待播队列）+「分钟」输入（默认 30）
  +「设置倒计时」；预设 15/30/60/90 分钟与「取消停止任务」分两行（原版 flex-wrap 同样换行）；
  底部 output 显示倒计时剩余 / 当前条目结束 / 队列结束 / 没有停止任务。
- `sleep:<分钟>` 按原版校验 1–1440 整数，失败回显「睡眠定时请输入 1–1440 分钟」；成功
  `SetSleepTimer(分钟*60)`。停止条件经 experience `stop-off/current/queue`，AB 与 sleep 状态
  共用引擎快照；`tick` 同步 `bar-stop-condition` / `bar-timer-status` / `bar-ab-summary` /
  `bar-position-ms` / `bar-ab-a-default` / `bar-ab-b-default` / `bar-speed-default`。
- 播放条徽章改为文字：`AB` /「已标 A」/ 倒计时 `m:ss` /「本曲后暂停」/「队列后暂停」，
  按原版 `badge-ab` / `badge-sleep` 的显隐与文案规则；AB 标 A/B 改走 experience `mark-a`/`mark-b`
  与设置页共用同一份 `pending_a`，「应用区间」校验 B 晚于 A 且不超过曲长。

- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo test --manifest-path
  slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过：24 passed / 0 failed /
  2 ignored（新增 `playback_time_parser_matches_web_behavior`）；`cargo build` 源码与 Slint
  编译通过，仅因当前已运行的 `Sonora-Slint.exe` 占用而无法替换可执行文件（需关闭进程后重启）。
  未拉 GUI（用户自行重启验收）；未写入 `声屿迁移验收.html`。

## 57. 验收截图反馈：竖版桌面歌词折行 / 歌手页封面糊（2026-12-18 19:57）

- 竖版桌面歌词（图1）：歌词区原先固定 `lyric-size * 1.35` 单行高 + `clip: true`，`line` 用
  `word-wrap` 折行后第二行被裁半截；且竖版没有描边/阴影/已唱层（只有单一纯白 Text，看着发虚）。
  改为横竖共用同一套 Text 层（阴影 + 8 向描边 + 未唱底 + 已唱渐变覆盖）：竖版文本宽取容器宽、
  `wrap: word-wrap` + 水平居中，外层高度按 `vbase.preferred-height + outline-width` 自适应不裁切；
  已唱覆盖层按容器宽 × progress 裁切（单行精确、多行按比例近似）。横向逐字滚动逻辑保持不变。
- 歌手页封面（图2 红框）：`build_library_models` 写进 `collections` map 的歌手 cover 用的是列表
  头像 54px 档，详情 Hero 最大 210 逻辑 px（再乘 DPI）被放大发糊；专辑 168 档对 2x 屏也偏小。
  改为列表头像仍 54、`collections` map 歌手/专辑 cover 统一 212 档（只给详情 Hero）。
- `cover_display_for`：目标物理像素 > 320 时直接用原图（Lanczos3 缩到目标），不再拿 320 档缩略图
  放大（2x 屏 212 档 = 424 → 原图；歌单 Hero 168 在 2x = 336 也走原图）。
- 验证：`cargo build`（exe 19:57）；临时 `examples/dl_shot.rs` 用软件渲染器离屏截竖版/横版各一张，
  核对竖版两行完整居中、已唱覆盖生效、横版单行无回归后删除；未拉 GUI、未写 `声屿迁移验收.html`。

## 58. 验收清单 S076–S085 修复（2026-12-18 20:05–20:25）

### S076 定时任务与剩余进度
- 播放工具「定时」页新增「当前终止任务」标题与进度条；`tick` 按本次设定总秒数折算剩余比例
  （`bar-timer-progress`，暂停仍计时）。新增 `sleep_total_secs`，预设/自定义/设置页/循环都记录总时长；
  取消停止任务由引擎 `stop-off` 清空状态时归零。

### S077 倍速输入与步进
- 速度页改为两行：预设按钮行 + 自定义输入行（`0.25–4`，步进 `0.05` 的 −/＋ 按钮）。
  `FpInput` 增加 `commit-on-blur`（仅在文本改过后失焦提交）；`speed-default` 变化回填输入框。
- Rust 统一 `apply_playback_speed`（校验 0.25–4、两位小数、落盘 settings.speed）；
  新增 `speed-step:<text>|<delta>`，非法输入在面板底部显示错误。预设/输入/步进共用同一校验。

### S078 AB 状态 / 区间
- 确认循环页显示 AB 摘要（未设置循环 / 已标 A / 循环起止）、标 A / 标 B 并循环 / 清除、
  A/B 输入与应用区间；引擎 `mark-a`/`mark-b`/`SetAbLoop` 与徽章同一份状态，输入校验 B 晚于 A 且不超曲长。

### S079 声音与输出子页
- 更多菜单「声音与输出」不再直接跳均衡器设置页，改为独立子页：实际输出（含引擎提示）、
  期望输出下拉（跟随系统默认 + 枚举设备 + 缺失偏好标「（未连接）」）、状态行、说明、
  「刷新设备」「重新连接」「Windows 声音设置」「均衡器与无缝 / 淡入」。
- 新增 `OutputOption`、`bar-output-*` 属性与 `output:*` 动作：枚举复用后台 cpal 列表
  （`output_refresh_for_menu` 区分更多菜单与设置页，不误开设置页下拉）；重连/选设备共用
  `switch_device`，选择先落盘偏好再重连，结果回写状态行。播放工具底部「声音与输出」也进入该页。

### S080 返回入口与原文翻译切换
- 更多菜单所有子页统一由头部返回箭头返回根页（含新输出页，返回同时收起下拉/停止条件浮层），
  不再使用底部「返回」长条。
- 移除 Slint 额外提供的逐句歌词玻璃面板（`LyricsPanel` 不再实例化、菜单不再有「歌词面板」入口），
  逐句定位留在听歌页；独立歌词弹窗「时间校准」页提供真实两态分段开关「原文 / 原文 + 翻译」，
  与播放页「译」按钮和设置共用 `lyric-mode`/`lyric_translation` 状态。

### S081/S083 歌词面板去留与下载入口
- 按 S083 定案移除重复歌词面板；歌词页直接提供「歌词设置」「下载 / 更换歌词」「导入歌词文件」
  「导出歌词」「回到当前句」。「下载 / 更换歌词」、右键「快速下载歌词…」、设置页「在线歌词来源」
  统一打开独立歌词弹窗并自动搜索，不再先切全屏听歌页。

### S082 回到当前句
- 歌词页新增「回到当前句」（`locate-fixed` 图标在 42px 行内垂直居中）：`lyric-return-current`
  → `return_current_lyric()` 校验有歌词后切到播放页并调用 `AppWindow.follow-lyric-current()`
  → `ListeningPage.follow-lyrics()` → `LyricDrum.follow()` 复位手动浏览并滑回活动句。

### S084/S085 独立歌词弹窗与搜索
- `LyricsDownloadPopup` 扩为独立三页歌词弹窗（680×600，`PopupWindow`，不切换听歌页）：
  「时间校准」（±0.1s、长按连发、归零、显示语言、当前歌词/版本）、
  「来源下载」（当前歌词与版本切换/删除、可编辑歌名/歌手、搜索、候选列表与来源匹配星级/百分比）、
  「导入文件」（选择 .lrc/.krc/.yrc/.qrc/.ttml/.xml/.txt，保留时间校准）。
- `open_lyrics_dialog_for(track, tab)` 统一入口；`lyric_dl_search(title, artist)` 支持修改查询词，
  结果带纪元/查询词回填；候选按本机 `candidate_rating` 排序并展示匹配度，来源失败单独显示在提示行，
  不硬编码结果数；歌词版本切换/删除、延迟调整（非当前曲读盘修改）、导入结果回填都由 tick 同步。
- 核心 `lyrics::online` 新增 `candidate_rating`（与原版 lyric-quality.js 同权重）、
  `dedup_candidates`（按来源+候选 id 去重，id 缺失按元数据）与单元测试；
  `search` 统一走去重+匹配度排序，右键/菜单/批量路径共用同一候选来源。
- 听歌页顶部歌词设置按钮改发 `open-lyric-dialog(0)`，各入口都不再调用 `set_listening(true)` /
  页内 sheet 3。

- 验证：`cargo check` / `cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target`
  通过（`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz`，exe 20:21）；
  `cargo test --manifest-path slint-app/Cargo.toml` 24 passed / 0 failed / 2 ignored；
  `cargo test --manifest-path crates/sonora-core/Cargo.toml lyrics::online::tests` 2 passed / 3 ignored。
  未拉 GUI（用户自行重启验收）；未写入 `声屿迁移验收.html`。

## 59. 竖版桌面歌词改成真正的竖排（原版 vertical-rl，2026-12-18 20:30）

- 需求：用户确认 §57 的竖版只是「窄窗里横向文字折行」的近似，要求做成原版真竖排。
- 原版口径（`app/desktop-lyrics.css` / `desktop-lyrics.js`）：`writing-mode: vertical-rl;
  text-orientation: mixed; letter-spacing: .08em`，原文列在右、译文列在左（`#desktop-drag`
  `row-reverse; gap:10px`），两列高 100%、各自 `overflow:hidden` 纵向滚动；单列从上到下排，
  中文/假名直立、拉丁字母与数字顺时针侧转 90°；逐词已唱层（`.desktop-word::after`）
  `clip-path: inset(0 0 calc(100% - progress) 0)` 即词内从顶向下揭示，渐变覆盖整个文字盒；
  滚动 `target = max(0, word.offsetTop - viewH*.45)` 再按 `scrollHeight-clientHeight` clamp，
  译文列按原文列滚动比例跟随；译文描边 ×.7、跟随渐变时 82% 不透明。
- 实现：新增 `slint-app/src/desktop_vertical.rs`。Slint 没有 writing-mode / 文字旋转，改由
  Rust 用 Skia 直接把整列排成带 alpha 的位图（按物理像素渲染、每个字步进取整物理像素，Slint
  1:1 显示，避免双线性采样的模糊）：
  - 原文底图 = 阴影（下移 1px #000000a8）+ 描边（居中 0.5px 外扩）+ 未唱色填充；
    每个时间轴词再出一张「已唱渐变」切片位图（渐变 shader 按整列盒与 CSS 角度算，词切片只平移
    采样点），Slint 逐词用 `height: layer.height * progress` 裁切从顶露出，进度 = 原版
    `smoothstep((t-start)/dur)`（整行模式/关闭逐字渐变时单伪词整句点亮）。
  - 译文列：整列一张（跟随渐变 82% 或自定义纯色，描边 ×.7、阴影同原文）。
  - 字体按原版 fallback：原文 600 → Segoe UI Semibold (`seguisb.ttf`) + 微软雅黑 Bold
    (`msyhbd.ttc`)；译文 500 → Segoe UI Regular + 微软雅黑 Regular；直立判定 CJK/假名/谚文/
    全角（含 CJK 标点），其余字符旋转 90°（旋转直接烘焙进位图，不走 Slint 的 transform）。
  - `app-window.slint`：新增导出 `DesktopWordLayer { top, height, progress, image }` 与
    DesktopLyrics 属性 `v-orig-base/w/h/words/scroll`、`v-trans-image/w/h/scroll`；歌词区横向
    VerticalLayout 加 `visible: layout-mode == 0`；新增 `vroot` 竖版块：两列水平居中（译文左、
    原文右、gap 10px）、顶部对齐、各自 clip + 负 y 滚动；原文列底图 + 逐词已唱裁切层。
  - `main.rs`：`update_desktop_lyrics` 同时吐出逐字 `words`（整行/无渐变时为空）；新增
    `update_desktop_vertical`：以「行/译文/词边界/字号/DPI/配色/描边/阴影/角度」做 key 缓存
    （`App.desktop_vertical`），命中时每帧只 `VecModel::set_row_data` 变更的词进度（阈值 5e-4）
    和两列滚动量；竖向模式滚动 `viewH = 窗高 - 63`。
- 验证：临时 `examples/dl_vshot.rs`（MinimalSoftwareWindow + 软件渲染器，直调
  `desktop_vertical::render` 注进 DesktopLyrics）核对 244×400 两张：中文原文直立竖排（已唱
  渐变「所谓破晓」/未唱白字「生来自由」）+ 左侧英文译文 90° 侧转；英文原文竖排逐词进度
  「we are gon…」切在词中；760×106 横向单行无回归。核对后已删临时示例与截图。
  `cargo build` 通过；未拉 GUI（用户重启验收）、未写 `声屿迁移验收.html`。
- 注：同时在写的另一批用了 §58（S076–S085），本节顺延 §59；代码里本特性不再标 S 编号。

## 60. S076–S085 返工：歌词入口对齐原版 + 播放工具定高（2026-12-18 20:50–21:07）

用户验收反馈：三合一百叶窗式歌词弹窗过度设计，要求按原版拆开。

### 歌词入口（对齐原版）
- 更多操作 → 歌词 子页恢复原版四项：**歌词设置 / 桌面歌词 / 下载·更换歌词 / 导出歌词**；
  去掉「导入歌词文件」「回到当前句」两项入口（`lyric-return-current` / `lyric-import` 菜单动作移除），
  导出只保留菜单这一处，不与其它按钮重复。
- **歌词设置**改为 `PlayerMoreMenu` 第 6 页浮层（360px 宽、贴更多按钮右下角、与原版 compact-form
  同款）：返回箭头回「更多操作」根页；内容只留「当前歌曲 · 时间校准」（− / 值 / ＋ / 归零，长按 420ms
  连发 120ms 步进，范围 ±30s 即时保存）+ 状态行 + 两个整宽按钮「歌词来源与下载…」「导入歌词文件…」。
  去掉显示语言开关（原版面板不放，翻译由播放页「译」控制）。听歌页顶部歌词设置按钮改为直开菜单第 6 页
  （`menu-page=6`），不再用居中 sheet；删除 listening-page 旧 sheet 2/3（约 390 行）与旧居中弹窗。
- **下载 / 更换歌词**为独立 Modal（720×680，对齐原版 openModal「下载歌词 · 歌名」），不再带分页：
  当前歌词（当前使用来源 + 已保存版本列表：点版本切换、行内「删除」需再点「确认删除」）；
  搜索歌词（歌曲名/歌手两栏输入 + 搜索按钮，占位提示）；候选列表（歌名、歌手·专辑·时长·来源、
  「来源匹配 ★★★★☆ · xx%」）；底部说明。点候选进入**预览页**：显示歌词原文+按时间轴配对的译文
  （前 50 句，可展开完整；同步/纯文本 + 句数 + 译文句数），底部「返回搜索」回候选列表、「保存并使用」
  落盘后关窗 toast；失败留在预览页并回写提示。
- 后端：`lyric_dl_pick` 改为只下载解析（不落盘）→ 预览；`lyric_dl_save` 才写盘（保留已有延迟、
  保留 `save_for_record` 的 warning）；新增 `lyric_dl_preview` / `lyric_preview_lyrics` 槽与
  `preview_lyrics_text`；搜索/保存/预览结果都带页面纪元，切歌或重开作废。删除旧的
  `lyric_dialog_import` / 三合一弹窗相关 props、callbacks（`open-lyric-dialog`、dialog-adjust/reset/
  set-translation/import）与 dead methods。
- 来源失败不再红色单列也不拦结果：候选照常展示，`warnings` 以灰色小字放在状态行下方。
  核心 `lyrics::online` 新增 `decode_search_payload`：插件信封整体反序列化失败时逐条保留可解析候选并
  把解析错误并入 warnings（单来源失败/单条坏数据不丢整批），补单测；实际插件用
  `SONORA_PLUGINS_DLL=../sonora-plugins/target/release/sonora_plugins.dll` 跑 live 测试通过
  （网易云/酷狗/QQ 均有候选返回并下载成功）。同时 `sync_lyrics` 无歌词时归零 delay/delay-text。

### 播放工具定高
- `PlayerMoreMenu.tool-page-h` 固定 224px（原 136/88/216/88 随 tab 跳变），循环/速度/定时/定位四页
  共用同一容器高度与底部错误行/直达按钮位置；总面板高度固定 422px，切 tab 不再上下弹跳。
- 交付：`cargo test --manifest-path crates/sonora-core/Cargo.toml lyrics::online::tests` 3 passed/3 ignored；
  `cargo test --manifest-path slint-app/Cargo.toml` 24 passed/2 ignored；debug 构建 exe 21:06:53 通过。
  未拉 GUI（用户自行双击验收），未写 `声屿迁移验收.html`。文档顺延 §60（隔壁占了 §59）。

## 61. 验收截图反馈返工：播放工具动态高度 + 下载歌词列表/外观（2026-12-18 21:30–21:43）

### 1. 播放工具：去掉固定 224px，改动态高度 + 固定顶边
- `tool-page-h` 按各 tab 实测内容定高：循环 132 / 速度 80 / 定时 198（有倒计时进度条时 214）/ 定位 82；
  `body-h = 120 + tool-page-h`，按钮紧跟内容，不留旧版固定高度造成的大片空白，也不溢出。
- `AppWindow` 新增 `bar-menu-page`（与 `PlayerMoreMenu.page` 双向绑定）；菜单打开时归 0。
  播放工具页（page==1）的 y 锚点改用固定参考高度 412px（最高页）而不是 `self.height`：
  切 tab 时面板顶边/标题/页签屏幕位置不动，高度从底边收放；其它页仍按实际高度贴更多按钮。
- 听歌页顶部菜单本来是顶边定位，动态高度自然向下收放。

### 2. 下载歌词弹窗：候选列表不显示（根因）+ 对齐原版外观
- 截图复现「找到 18 个歌词版本」但下方空白：列表页内容 `VerticalLayout` 只有 `vertical-stretch`
  没有显式高度，结果区 `Rectangle{vertical-stretch:1}` 被算成 0 高；且候选 `Flickable` 的
  `content-height` 依赖条件子树 `preferred-height`（初现为 0）。
- 修复：Modal 改为绝对区域 `ModalHead` + 内容 `Rectangle`（`y:49; height:parent.height-49`），
  内部 `VerticalLayout` 明确 `x/y/width/height`；候选列表 `content-height` 改为显式
  `rows.length * 92px + 8px`，不再依赖 `preferred-height`；预览文本也改为显式行高
  （新增 `preview-lines`，Rust 统计完整预览行数）。
- 外观对齐原版：两个 `tool-section` 风格卡片（当前歌词 / 搜索歌词，圆角 12 描边 + Theme.panel 底）；
  版本行独立描边圆角行（12px 标签、「使用中 / 使用」、行内「删除→确认删除」，最多 3 行内滚）；
  搜索表单两栏上标签+38px 输入框+主按钮；候选 84px 卡片（14/16 内边距、标题 13/600、
  副行 11 灰、来源匹配 11 主色）；底部 `toolNote` 折叠卡「来源、匹配评分与保存」（默认收起，可展开）。
- 缺少已保存版本行的根因：Slint 下载/导入只调 `save_for_record` 未调 `archive_version`
  （原版 Tauri store_lyrics/import_lyrics 都归档）。现下载预览带 `download:provider:id / provider`
  版本 key，保存时归档；导入重写为对齐 Tauri：KRC 走字节解析、4MB 上限、保留旧延迟/旧译文、
  `import:{digest12}` + `本地导入 · 截断文件名` 归档。`当前歌词` 只在本地源真实存在（或正在使用本地）
  时列「本地文件歌词」，不再误标使用中。

- 验证：`cargo test --manifest-path crates/sonora-core/Cargo.toml lyrics::` 46 passed / 4 ignored；
  `cargo test --manifest-path slint-app/Cargo.toml` 24 passed / 2 ignored；debug 构建
  exe 21:43:02 通过并随后又补本地行判断再构建通过。未拉 GUI（用户自行双击验收），未写验收 HTML。


## 62. 验收清单 S086–S095 修复：更多菜单补全 + 重定位/评分/后台控制独立弹层 + 封面分级预览（2026-12-18 21:40–22:05）

### 更多菜单「歌曲与文件」补齐（S088–S090）
- `player-bar.slint` `PlayerMoreMenu` 第 3 页按原版 `fileActions` 扩为 9 项：补全/更换封面、**歌曲详情与文件路径**、复制完整路径、打开所在目录、**重新定位文件**、**绑定 / 播放 MV**、**导入歌词（QRC/TTML/YRC/LRC）**、**剪取片段**、**分享收听次数**；面板内高 418px。
- `main.rs` `dispatch_more_action` 新增 `details` / `bind-mv` / `clip` / `share-plays` / `open-rating` / `background` 分支；统一先把 `menu_ctx` 指向当前播放曲目，复用 `show_track_details` / `open_clip_editor` / `open_share_track` / `import_lyrics`，避免右键上下文串歌。
- **MV（S089）**：`open_mv_for_current` 检测到已绑定且可用的 MV 直接 `open_now_mv()` 播放；未绑定/失效则弹出新增的 `MvChoosePopup`（`mv-popups.slint`，`MvChooseRow`），列出视频索引并标注当前绑定/失效/已绑定曲目数，点选即 `mv_bind_commit`；新增 `App` 字段 `mv_choose_track` 与 `on_mv_choose_pick/close`。
- **S087 导出一致**：右键「文件与歌词」子菜单补上「导出歌词…」行（`SongMenuCtl.export-lyrics` 原来只声明未摆入口），与更多菜单共用 `export_lyrics(_for)` 的 LRC 排版与保存框；子菜单页 3 高度 307→340。

### 重定位弹窗（S093 / S133）
- 新增 `RelocateDialog`（`player-bar.slint`）：展示歌名与原文件路径，三个按钮「取消 / 选择具体音频文件 / 选择移动后的文件夹」；AppWindow 增 `relocate-open/title/path` 与 `relocate-pick-folder/file/cancel` 回调，覆盖层放在听歌页之后（后声明盖在上面）。
- `main.rs` 新增 `open_relocate_for_current / open_relocate_popup_for / relocate_popup_pick / relocate_popup_run`：按选择在后台线程执行原生文件/目录框，单文件走 `confirm_replace_diff` + `relocate_track_confirmed`（含重复记录合并询问），目录走 `relocate_track` 严格匹配，取消不改库；右键 `relocate_menu_track`、播放条 `on_bar_relocate`、修复行 `repair_relocate_one` 全部改走同一弹窗。

### 评分与后台控制独立弹层（S094 / S095）
- 评分：更多菜单「评分…」改为 `action("open-rating")` → `open_rating_for_current` 设 `menu_ctx` 后打开与右键相同的 `RatingDialog`（移除菜单内叠加星按钮列表页）；封面层与评分遮罩从页面中段移到听歌页/队列之后绘制，听歌页全屏时也能盖住；`RatingDialog` 加悬停预览、逐颗点选与清除/关闭。
- 后台控制：更多菜单「后台控制」与播放工具底部「后台控制设置」→ `action("background")` 打开新增的 `BackgroundDialog`（原版 `openBackground` compact form）：托盘/快捷键两个开关、五组快捷键点选录入与取消、保存后台设置 / 恢复默认 / 关闭、状态行；直接绑定 AppWindow 现有 `close-to-tray/shortcuts/sc-*/sc-recording/sc-status` 与 `set-close-tray/set-shortcuts/record-shortcut/cancel-record/save-background/reset-shortcuts`，不跳设置页。

### 封面编辑器（S091）
- `CoverEditorPopup` 重做（`tool-editors.slint`）：顶部当前封面 **320 大图档 + 96 列表档**两级预览，无封面时显示图标 +「暂无封面」空状态；在线候选行展示真实封面缩略图（新增 `CoverCandidateItem.preview: image`，后台线程下载前 10 张并用 `image` 解码 RGBA，`tick_cover_search` 回填到行模型，带 `cover_preview_epoch` 防旧搜索串图）、歌名/歌手·专辑、来源与匹配分；保留搜索/本地图片/点击套用。
- `AppWindow` 增 `cover-current-image / cover-thumb-image`；`open_cover_editor` 用 `cover_display_for(..., 140/48)` 取两档图；套用仍走 `covers::assign` 同步生成 96/320 两档。

### 歌词搜索展示（S086）
- `sync_lyric_download_for` 的「当前歌词」在来源后追加现有歌词首句（28 字截断）；歌词下载弹窗沿用 §60/§61 的独立 Modal（后台搜索、当前版本、候选歌名/歌手/匹配度/预览保存），打开不切播放页不跳全屏。

### 验收清单与人工路径
- 更新 `声屿迁移验收.html`：`const R` 增补 S086–S091、S093–S095 结论（S092 保留原并案结论），并在页面末尾追加「人工验收路径（S086–S095）」区块。
- 验证：`cargo test --manifest-path slint-app/Cargo.toml` 24 passed / 0 failed / 2 ignored；`cargo build --manifest-path slint-app/Cargo.toml --target-dir src-tauri/target`（带 `SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz`）通过，debug exe 22:04。未拉 GUI（用户自行双击验收）。

## 63. 下载歌词弹窗：候选列表 / 预览区高度塌陷（2026-12-18 22:2x）
- 根因：`tool-editors.slint` 列表页与预览页外层 `VerticalLayout` 写了 `alignment: start`。Slint 里主对齐非 `Stretch` 时会忽略主轴 stretch、按 preferred-height 摆放，而 `Rectangle` 的 preferred-height 为 0 → 带 `vertical-stretch: 1; clip: true` 的结果区/预览区塌成 0 高，搜索已完成 9 条候选也只剩大片空白。
- 修复：两处外层 `VerticalLayout` 去掉 `alignment: start`（恢复默认 stretch）；候选结果区加 `min-height: 96px`，预览歌词区加 `min-height: 120px` 兜底；候选 `Flickable` 与其内 `VerticalLayout` 补显式 `x/y: 0`，内部滚动与 `content-height: rows.length*92px+8px` 保留。
- LRCLIB 解码报错仍是单来源失败，只进 `warning-text` 灰字，不拦其它来源候选。
- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过，debug exe 22:26。未拉 GUI。

## 64. 背景模糊补齐：对齐原版 backdrop-filter 入口（2026-12-18 22:5x）
- 原版 `#modal-mask` 统一给所有 `openModal()` 中间弹窗 `blur(9px)`；Slint 每个弹窗自绘遮罩，此前仅 `Sheet`（Prompt/Confirm/PlaylistPick/Blocklist/WallpaperImport）、`PlaylistEditDialog`、`PlaylistCoverDialog`、`ShareImagePopup`、`TrackPickPopup` 有 `backdrop-blur`。
- 补齐 `backdrop-blur: 9px`：`TagEditorPopup`、`ClipPopup`、`SpectrumPopup`、`SmartPlaylistPopup`、`CoverEditorPopup`、`TrackDetailsPopup`、`LyricsDownloadPopup`（`tool-editors.slint`）；`MetadataBatchPopup`、`DecryptPopup`（`tool-popups.slint`）；`MvBindPopup`/`MvDetailsPopup`/`MvChoosePopup`（`mv-popups.slint`，该文件行尾混用按行内插入未改行尾）；`RelocateDialog`（`player-bar.slint`）；评分遮罩（`app-window.slint`）。
- 原版独立入口：`WhatsNewPopup` 改 90% 主题底 + `blur(12px)`（原为 `#000000cc` 无模糊）；歌手页字母索引条 `artist-list.slint` 补 `blur(10px)`（删掉过时的「Slint 没有 backdrop blur」注释）；全屏退出钮 `NpIconButton` 新增 `glass` 属性（暗色 55% 底 + `blur(8px)`）并在 `cover-fullscreen` 实例开启。
- 未改：`OnboardingPopup`（原版无模糊）、`BackgroundDialog`（原版为无遮罩浮层，Slint 现为全窗暗幕，属另一类还原差异）；封面全屏查看器 / EQ 配对浮层 / 封面张数角标 Slint 未迁移对应结构；更新退出遮罩无对应界面。
- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过，debug exe 22:49。未拉 GUI。


## 65. 返工：封面编辑器按原版重做 + 候选缩略图全量并发/异步套用 + 后台控制改原版浮动面板（2026-12-18 22:45–23:00）

### 封面编辑器（S091 返工）
- 按原版 `covers.js` 结构重写 `CoverEditorPopup`：720px 模态，标题栏「补全 / 更换封面 — 歌名」+ 关闭；顶部 76px 当前封面（无封面占位）+ 歌手；`tool-section` 风格「搜索封面」卡片（歌曲名 / 歌手两栏、来源可循环 all→apple→netease、选择本地图片、搜索封面）；候选为单列卡片：80px 缩略图 + 歌名 / 歌手 / 专辑·时长 / 来源·匹配分·理由 + 「使用此封面」按钮；底部可折叠说明。整页 Flickable 滚动（显式 content-height，不依赖条件子树 preferred-height）。
- 候选缩略图：`spawn_cover_previews` 8 工作线程并发下载**全部**候选（不再只取前 10 张），`covers::previews/<hash>.img` 磁盘缓存；解码 RGBA 经 `cover_preview_result` 回填 `CoverCandidateItem.preview`，失败标 `preview_failed` 并由 UI 显示「预览失败 · 重试」（`cover_preview_retry`）；`cover_preview_epoch` 防旧结果串图。
- 套用封面改异步：`cover_apply` 只置 applying 并起后台线程读缓存/下载，tick 取 `cover_apply_result` 再 `apply_cover_bytes`；失败留在弹窗显示原因。UI 在没有预览时显示「预览加载中…」或重试按钮、不提供套用，避免盲盒与「点了没反应」（原实现 UI 线程同步下载 + 只拉前 10 张缩略图）。
- `cover_search` 接收表单三参数（歌名/歌手/来源），状态文案对齐原版「找到 N 个封面，请核对后选择。」并附来源失败 warnings。

### 后台控制（S095 返工）
- 放弃居中大卡片，改回原版 `showFloating("后台控制")` 的 `.floating-panel + .compact-form`：360px 宽、标题 + 关闭、点窗外收起、内容超长 Flickable 滚动。面板高按内容显式 646px（body-h 572），不再裁切按钮。
- 结构对齐原版 JS 顺序：两个 `.setting-row`（70px 高、底边发丝线、36×21 主题开关，标签+说明）、`.shortcut-section`（标题 + 5 条 48px 边框行：左标签/小字说明 + 右 128×32 等宽键块、录入中高亮）、说明文案、`.card-actions`（保存后台设置 / 恢复默认 / 取消录入）、状态行。
- AppWindow 锚点：听歌页贴右上（54px），主界面贴更多按钮右侧上方；窗口不够高时面板内滚动。

### 验证
- `cargo test --manifest-path slint-app/Cargo.toml`：24 passed / 0 failed / 2 ignored；`cargo build --target-dir src-tauri/target`（`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz`）通过，debug exe 22:58。未拉 GUI。
- `声屿迁移验收.html`：更新 S091 / S095 结论与手工验收路径文案。

## 66. 验收清单 S096–S100 修复：队列留白/清空入口/单曲菜单/歌手跳转 + 插件缺失空态（2026-12-18 23:10–23:35）

### 播放队列（S096–S099）
- **S096 留白与序号间距**：`queue-panel.slint` 移除顶部「清空待播」工具条（原占 30px 高），信息行下不再空出 50–60px；主 `VerticalLayout` 显式 `spacing: 0px`，信息行改由 `HorizontalLayout` 承载 padding（Text 非布局元素，原 `padding-*` 不生效）：左右 20px、底部 16px 对齐原版 `.queue-info`；队列行左内边距 8px→0，序号列左缘从约 30px 收到约 14px（对齐原版 body padding-left 12px 量级），悬停行底色左缘同步贴齐。
- **S097 清空入口**：顶部重复按钮已删除，只在右上「更多」菜单保留「清空队列（保留当前）」；`sync_queue_menu` 的 `can-clear` 改为「当前曲目之后还有待播行」才可用（仅剩当前与已播时禁用）。
- **S098 队列单曲菜单**：根因是 `app-window.slint` 里歌曲菜单与全窗命中层声明在 `qp` 队列抽屉之前，被抽屉整块盖住；现将这两块移到 `qp` 之后（仍在 toast / 播放条浮层之前）。`queue-panel.slint` 行本体、歌名、歌手、收藏心、更多、移除、编辑态勾选框与拖动手柄统一加右键 `pointer-event`（按下即 `open-row-menu`，拖动手柄右键不启动拖动）。
- **S099 点歌手保持队列**：`SongMenuCtl.on_open_artist` 去掉 `set_queue_open(false)`，只切左侧内容到歌手页；队列抽屉保持展开。

### 插件管理（S100）
- `app-window.slint` / `settings-page.slint` / `settings-pages-library.slint` 新增 `plugin-present` 透传；`PagePlugins` 在 `plugin-present=false` 时不再渲染插件卡与启用勾选框，改为固定 84px 的「尚未安装扩展插件」空态（对齐原版 `.cast-empty`），能力说明随 `plugin-present && plugin-enabled` 切换；插件已加载时标签随状态显示「已启用 / 已停用」，卡片显式高 125px。
- `main.rs` setup 以 `exe 目录/plugins/sonora_plugins.dll` 是否存在写 `plugin_present`（不把开发树回退加载当成已安装）；`on_set_plugin_enabled` 二次校验 `plugin_present`，缺失时拒绝写入并 toast 提示。

### 验收清单与验证
- `声屿迁移验收.html`：`const R` 增补 S096 / S098 / S099 / S100「改」结论（S097 保留原「定」），页面末尾追加「人工验收路径（S096–S100）」区块（保留 S086–S095 区块）。
- 验证：`SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（注意 Windows 用 `file://D:/...` 两斜杠，`file:///D:/...` 会 os error 123）；`cargo test --manifest-path slint-app/Cargo.toml` 24 passed / 0 failed / 2 ignored。未拉 GUI（用户双击验收）。


## 67. 验收清单 S196–S210 修复：外观/壁纸导入/播放设置（2026-12-19 19:xx）

### 外观与动态壁纸（S196–S202）
- **S196 背景模式预览**：`settings-pages-general.slint` 新增 `BgPickArt`（58×32 小样，配色与 `ModeThumb` 十种模式一致）；「启用的背景模式」勾选列表每行加 `bg-kind(key)` 小样，行高 34→42px。
- **S198 壁纸页提示与图标**：`WallRail` 标题下改「类型 · 已缓存 N 张」（`wallpaper-kind` 由 `wallpaper::kind_label` 写入）；「导入壁纸 / 暂停」改 `ChipButton` 带 `folder-plus` / `pause` 图标。
- **S199 预览缺失与重试**：`WallThumb` 增 `state`(0 生成中/1 就绪/2 失败) 与 `note`；`wallpaper.rs` 拆出 `preview_for` / `spawn_thumb` / `retry_thumb`，失败写明原因（文件不存在 / 未能抽取视频封面 / 场景暂无预览 / 预览图无法读取），缩略图左上角可重试；主预览无帧时显示「正在渲染预览…」或错误原因 + 「重试」（`retry-wall-preview` 递增 revision 复位 Renderer）。导入时把候选 `preview` + `preview_modified` 写入 `settings.preview_path/preview_modified`，重开直接复用。
- **S200/S201/S202 导入壁纸**：`on_show_wallpaper_import` 改为先弹文件夹选择再扫描（`pick_wallpaper_folder`），弹窗去掉长说明与「选择文件夹」按钮；`WallpaperImportDialog` 重写为原版 `#modal` 形态：标题「选择动态壁纸」+ 关闭、640×540 圆角卡、候选行 = 100×58 预览小窗 + 标题 + 类型说明 + 「不再显示 / 导入并启用」按钮（带图标）；`wallpaper_import::scan` 增 `preview/preview_modified`（`project.json.preview` 或 `preview.*`），`import` 结果一并返回；导入成功关弹层并 toast「已导入并启用：<标题>」，隐藏候选写黑名单并即时移出列表 + toast「已隐藏：<标题>」；空目录 / 全被隐藏分别 toast 说明。
- **S197 / S210 保留**：壁纸窄窗/毛玻璃、其余播放设置沿用现状。

### 播放设置（S203–S209）
- **S203 输出设备**：`DeviceOption` 增 `available`；`output::list_devices_detailed()` 返回 `(名称, 是否接入)`，`endpoint_jack_connected` 经 `IKsJackDescription` 读 `KSJACK_DESCRIPTION::IsConnected`（驱动不实现时负缓存并按可用）；`resolve_device_excluding` / 引擎 `handle_endpoint_changes`（`list_endpoints_with_state`）与 `old_exists` 均跳过插孔空置端点，使拔出回退、重新插上按新设备走策略、偏好仍保留。Slint 下拉置灰并显示「（未连接）」且 `TouchArea.enabled=false`；偏好设备完全不在枚举里时补一行置灰项；更多菜单同样只在可选列表放接入设备。
- **S204 实时输出链路**：改成渐变底 + 16px 光晕点（内 8px 实心点）+ 文本列 + 固定 76px 右贴采样率；设备行与后续行的分隔线靠 `FillRow.last: true` 去掉，实时链路框上下不再压线。
- **S205 播放详情频谱**：改 44px 行内「标签 + Switch」紧跟（不再把开关推到行尾）。
- **S206 独占输出**：提示语收短为一行（ASIO 说明保留在 CardNote）；卡片底部加 22px 金色斜线底纹。
- **S208 提示条对齐**：声道映射长说明由固定 60px 的 VerticalLayout+Text 改为 `CardNote` 流式换行，与其它提示条同宽、卡片随内容增高。
- **S209 交叉淡入**：新增 `SpinBox`（132×36 输入框 + 上下 chevron 步进）；`on_step_crossfade / on_commit_crossfade` 取代 `on_cycle_crossfade`，统一经 `App::apply_crossfade` 夹取 0–12000 ms、写引擎/设置并同步均衡器页读数；非法输入 toast「请输入 0–12000 毫秒」并回填；设置页显示纯数字（`<ms>`），秒读数仍给均衡器页。

### 验证
- `SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过；`cargo test --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 27 passed / 2 ignored；`cargo test --manifest-path crates/sonora-core/Cargo.toml --lib --offline --target-dir src-tauri/target` 389 passed / 10 ignored。
- 本机驱动不实现 `IKsJackDescription`（E_NOINTERFACE）→ 插孔探测按可用回退，仅验证不 panic；未接硬件实测热插拔。


## 68. 验收清单 S211–S225 修复：歌词设置 / 音乐库设置 / 后台与关于（2026-12-19 20:50，slint-migration）

### 歌词设置（S211–S215）
- **S211 移除「在线歌词来源」**：原版歌词设置无此项。`PageLyrics` 删掉该 ChipButton 与 `online-lyrics` 回调链（settings-page / app-window / main.rs 三层），在线搜索入口仍保留在播放栏与更多菜单的「歌词来源与下载」。
- **S212 配色独立入口**：设置页整块平铺的「桌面歌词配色」卡删除，`PageLyrics` 末行改「歌词样式与渐变配色…」按钮 → `open-style-window` 打开常驻的 DesktopLyricsStyle 独立小窗（对齐原版 openDesktopLyricsSettings）。`dl-*` 属性、`LyricPalette`、`push_lyric_palette` 及 ui 侧 8 个配色回调全部退场（样式小窗自己的回调保留）。
- **S213 字号输入框**：设置页字号行由只读 NumberBox+A± 改为 `SpinBox`（stepped ±1 / committed），新增 `step-desktop-font` / `commit-desktop-font`；`commit_desktop_font()` 校验 18–48，非法输入 toast「字号范围为 18–48」并回退旧值，合法值走 `save_desktop_style` 同步设置页、桌面歌词窗与样式小窗。样式小窗字号行也加了 MiniInput。
- **S214 宽度 + 双语**：样式小窗宽度行同样加 MiniInput（`commit-width`，范围 220–1600，`App::set_desktop_width_value` 按横/竖向夹取）；双语歌词开关此前已在（核对 Rust 侧 `toggle_bilingual` 写 lyric_mode）。窗高 728→900 容纳新内容。
- **S215 播放与操作卡**：样式小窗补齐原版「播放与操作」区：音量 BarSlider（`set_volume` → `App::set_playback_volume` 统一视频/音乐音量路径）、歌词偏移 −/读数(点击归零)/＋（±0.1s，`adjust_lyrics_delay`/`reset_lyrics_delay`，改后即时回读 `lyric_delay_text`）、锁定位置、点击穿透、提示语「Ctrl+Alt+L 解除穿透和位置锁定，也可从托盘菜单恢复。」、恢复默认配色；`push_desktop_style_window` 增推 volume/volume-label/offset-text。

### 音乐库设置（S217/S219/S220）
- **S217 预览卡片**：资源管理器对齐原版 `.folder-explorer`：左栏 300→250px、列距 20→12px、高度 376px 固定改 `clamp(320, 窗高×0.56, 620)`（新增 `window-height` 链路避免布局环）；目录卡 64→56px、30px 金色图标底、计数徽章化、悬停描边；右侧曲目预览**去掉每行分割线**，改 2px 间距 + 悬停高亮、行高 52→44px（S218 保留全量曲目不动）。
- **S219 扫描策略**：弃用 SubPanel 标题板，改原版 `.scan-policy` 紧凑底板（10/13px 内边距、24px 群组头 + 两条 48px 行）。
- **S220 添加文件夹**：新增 `DashedBox` 组件（Slint 无 dashed border，按 5px 段/4px 缝四边手工铺虚线），金色虚线描边 + 主色微底 + 悬停加深，图标金色、字号 11px，对齐原版 `.folder-add`。

### 后台与更新 / 帮助与关于（S222–S225）
- **S222 文案精简**：删「没有检测到旧版残留注册。」常驻行与本地更新卡底部重复的状态文本（顶部「当前版本」行 + preview/progress 已覆盖）。
- **S223 清理缓存弹窗（急）**：缓存治理实现从 `src-tauri/src/commands/cache.rs` **下沉到 `sonora_core::cache`**（build_report / clean_items / sweep_covers + 9 个测试随迁，Tauri 命令改薄壳委托）。Slint 侧新增 `CacheCleanDialog`（dialog-popups.slint）：说明 + 红色警告框（去向与不可恢复项）、六个可清理项 ListView（体积/可清理量/敏感项红标/空项禁用）、勾选驱动 `cache-set-checked`（Rust 维护 picked 计数与「清理 N 项」按钮文案）、二次确认勾选框 + `cache-confirm-clean`（逐项结果 toast、失败原因单列、完成后 reload_library）；「清理缓存…」按钮改开弹窗（`open-cache-dialog` 取代旧的一次性 `clean_cache`）。
- **S224 格式与帮助排布**：两列 FormatBlock 卡（内含占位 Rectangle 撑高）改原版单列 `.format-row`：`FORMAT_GUIDES` 常量（10 行，对齐原版 formats 数组）→ `FormatItem { title, note, rows: [FormatTagRow] }` 模型，Rust 按 6 个/行切标签行；搜索框不再是摆设——`format-query-changed` 回传 Rust 重建过滤模型（标题/说明/标签全参与匹配），空结果显示「没有匹配的格式说明。」。顺手修了 working tree 里从未编译过的三处硬伤：`AboutLink` 的 `underline`（Slint Text 无此属性）、`PlaylistEditDialog` 的 `%` 取模（改 `Math.mod`）、`SheetRow` 未使用组件删除、`eq-device-page` 的 `root.fill-span` 误引（改 `parent.`）。
- **S225 第三方许可**：`show-licenses` 改为应用内 `LicensesDialog` 弹窗：读 exe 旁 `THIRD-PARTY-NOTICES.md` 全文（缺文件时提示需完整便携包），并解析 `licenses/DEPENDENCIES.json` 把组件清单拼成「name version — license」追加在文末；不再只落盘/打开目录。

### 验证
- `SKIA_BINARIES_URL=file://D:/sonora-skia-binaries.tar.gz cargo build --manifest-path slint-app/Cargo.toml --offline --target-dir src-tauri/target` 通过（注意 file:// 后不能多一个斜杠，`file:///D:/` 会 os error 123 触发全量重编）。
- `cargo test --manifest-path crates/sonora-core/Cargo.toml --lib` 398 passed / 10 ignored（含迁入的 9 个 cache 测试）；slint-app 27 passed / 2 ignored；src-tauri --lib 72 passed；`cargo check --manifest-path src-tauri/Cargo.toml` 通过；`npm test` 171 pass / 0 fail。
- 未实测项：清理缓存实际执行（涉回收站）、许可弹窗长文滚动、样式小窗音量在视频播放中的表现——留人工验收。
