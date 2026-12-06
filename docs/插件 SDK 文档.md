# 声屿 Sonora 扩展插件 SDK（ABI v2）

核心程序把带第三方版权/服务合规风险的在线能力外置到独立分发的 DLL；插件不进源码仓库。
宿主实现见 `src-tauri/src/plugins.rs`，调用点分别在 `src-tauri/src/lyrics/online.rs`、
`src-tauri/src/library/covers.rs`、`src-tauri/src/commands/metadata.rs`（歌手简介）。

## 1. 放置与加载

- 插件 DLL 放在 **可执行文件目录下的 `plugins/`**，每个 DLL 独立加载；单个失败不影响其他插件。
- 兼容旧的 v1 单体包：exe 目录、`SONORA_PLUGINS_DLL` 指定的路径、开发树回退路径。
- v2 必须导出 `sonora_plugin_abi`（返回 `u32 = 2`）；高于宿主支持的版本会拒绝加载。
- 设置里可按插件名称独立启停（`Settings.plugin_enable`），通过 `set_enable_map` 进程内实时生效；
  调用时按能力过滤，未启用的插件不会收到请求。

## 2. 导出符号（C ABI）

| 符号 | 签名 | 说明 |
| --- | --- | --- |
| `sonora_plugin_abi` | `extern "C" fn() -> u32` | 返回 `2` |
| `sonora_plugin_manifest` | `extern "C" fn() -> *const c_char` | 返回 UTF-8 JSON 字符串指针，宿主会拷贝后释放 |
| `sonora_plugin_call` | `extern "C" fn(method: *const c_char, request: *const c_char) -> *mut c_char` | 方法名 + JSON 请求，返回 JSON 信封字符串 |
| `sonora_plugin_free` | `extern "C" fn(ptr: *mut c_char)` | 释放 `sonora_plugin_call` 返回的内存（必须与分配器一致） |

v1 插件可只导出 `sonora_plugin_name` 与上述 `call/free`，宿主会按固定能力集兼容。

manifest 示例：

```json
{
  "name": "示例歌词源",
  "version": "1.0.0",
  "capabilities": ["lyrics_search", "lyrics_fetch", "cover_search", "cover_fetch", "artist_info"]
}
```

能力名（manifest 里的 `capabilities`）：`lyrics_search`、`lyrics_fetch`、`cover_search`、`cover_fetch`、`artist_info`。
（旧 v1 包固定视为具备前四项；注意能力名是 `cover_*`，方法名是 `covers_*`。）
前端可用 `plugins_has_capability` 精确判定某个能力是否已启用。

## 3. 调用信封

`sonora_plugin_call` 的返回值必须是 JSON 对象：

```json
{ "ok": true,  "data": { "...": "..." } }
{ "ok": false, "error": "人类可读的错误原因" }
```

宿主只把 `ok === true` 的 `data` 交给调用方；其余情况按 `error` 提示，并继续尝试下一个插件。

## 4. 方法与请求/响应

| 能力 | method | 请求 | 响应 `data` |
| --- | --- | --- | --- |
| `lyrics_search` | `lyrics_search` | `{"title","artist"}` | `{"candidates":[{"provider","id","token","title","artist","duration_ms",...}],"warnings":[]}` |
| `lyrics_fetch` | `lyrics_fetch` | `{"provider","id","token"}` | 来源相关原始歌词对象；LRCLIB/酷狗用 `text`（LRC），网易云用 `yrc`/`text`，核心负责解析与翻译合并 |
| `covers_search` | `covers_search` | `{"title","artist","album","duration_ms","source"}`（`source` ∈ `all`/`apple`/`netease`） | `{"candidates":[{"title","artist","album","duration_ms","url",...}]}` |
| `covers_fetch` | `covers_fetch` | 来源相关 | 图片数据/URL，由核心下载并保存 |
| `artist_info` | `artist_info` | `{"name"}` | `{"bio": "歌手简介", "source": "可选来源"}`（也可直接返回字符串） |

核心侧保留：候选排序与音质打分、LRC/YRC 解析、翻译合并、封面打分与落盘、歌手信息的 UI 呈现。
插件只负责与在线服务交互并返回结构化数据。

## 5. 稳健性约定

- 请求与响应一律 UTF-8；字符串里不要内嵌 NUL。
- 插件调用发生在工作线程，避免长阻塞；超时与失败由核心的提示路径兜底。
- 返回指针必须由 `sonora_plugin_free` 可释放的分配器分配（Windows 上建议同一 CRT 的 `malloc`/`free`）。
- 不要在插件里写应用数据目录或改注册表；所有本地状态由核心管理。
- 缺失插件时 UI 会置灰对应入口并说明原因，不会静默失败。

## 6. 发布

插件随 `sonora-extras` 单独分发（仓库：`https://github.com/xueLan-io/sonora-extras`），
核心仓库不包含第三方服务实现。版本升级只需保证 ABI 不高于 `2` 并正确声明能力。
