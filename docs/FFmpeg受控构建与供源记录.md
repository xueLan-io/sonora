# FFmpeg 受控构建与对应源码

2026-10-18。承接“补齐 FFmpeg 供源材料”，采用固定源码自行构建。
本次只替换独立兼容组件和补齐构建/供源链，主程序原有原生优先解码、输出、EQ 和重采样策略保持现有实现。

## 源码与构建

固定输入为 FFmpeg 8.1.3、x264 提交 b35605ace3ddf7c1a5d67a2eb553f034aef41d55、dav1d 1.5.4。
精确 URL、大小、SHA-256 见 tools/media-build/sources.lock.json。
三份上游源码原包不做补丁；外部媒体依赖只保留 x264、dav1d。

在私有 MSYS2 UCRT64 环境使用 GCC、NASM、Make、Meson 和 Ninja 编译，
不更改系统 PATH。脚本与重建步骤见 tools/media-build/README.md。
不启用 nonfree、第三方库自动探测和网络协议，保留 FFmpeg 内建解码器/滤镜、H.264/AAC 输出及 file/pipe。
HEVC、VP9、Opus 等采用内建解码，AV1 使用 dav1d，不为测试生成而加入额外编码库。

## 随包供源与打包门槛

`FFmpeg-corresponding-source.zip` 保存三份完整源码、依赖、许可、无补丁声明、
构建脚本、实际构建配置与日志、工具链版本/包清单、DLL 导入表、二进制哈希和固定测试数据。
通用构建工具不嵌入源码 ZIP，版本、下载地址、运行时许可和 GCC 运行库例外均记录。
工具下载需联网，媒体源码已经在包内。重建不承诺不同工具链下二进制逐字节一致。

自 0.6 起的体积外置：这个 ZIP（以及 libmpv 的对应源码 ZIP）不再放进便携包，
改由同版本发行附件 `Sonora-<版本>-ffmpeg-source.zip`、`Sonora-<版本>-libmpv-source.zip`
提供，各自附 `.sha256`。包内以 media/SOURCES-EXTERNAL.md 指路，GPL/LGPL 的供源义务不变。

scripts/verify-media.py 校验源码 ZIP 内每个文件、必要源码和构建材料，
再核对其描述的二进制 SHA-256 与当前 ffmpeg.exe 相同。
打包前仍在 tools/media 上完整校验一次；缺失、过期或哈希不匹配即停止打包，
但只有运行时文件进入包内 media 目录。
旧 imageio/Gyan 原包仅作为历史构建输入保存在开发目录，不进入当前媒体分发清单。

当前组合二进制按 GPL-3.0-or-later 分发；x264 原许可为 GPL-2.0-or-later，dav1d 为 BSD-2-Clause。
Sonora 自编的媒体构建脚本单独提供 MIT 授权，覆盖重建/修改所需脚本，不改变整个主程序授权。
其他 Cargo 组件的许可文本缺口仍按 THIRD-PARTY-NOTICES.md 记录，本轮不宣称全项目许可审计完成。

## 验证口径

固定样本为自行生成的 HEVC 10-bit、AV1、VP9、Opus，来源和哈希记录在 tests/fixtures/media/provenance.json。
脚本验证实际解码、音乐跳转与双声道、H.264/AAC 输出；Rust 验证实际兼容音频读取和视频转换/取消/原文件保留。
编译能力清单检查不能替代每种编码的实片测试；全格式实片、多设备听感、HDR 和长时间使用仍属于人工验收边界。

本次验证结果：

- FFmpeg SHA-256：`b06e1ef9df9619073f64fdc289bfe3beb1993109742ab4e7f4d9fac57d25c5d8`。
- 二进制 34,518,528 字节，对应源码 ZIP 14,758,022 字节；源码清单覆盖 56 个文件。
- 17 组 CLI 样本/转换测试通过；50 个目标解码器确认存在，后者仅是能力清单检查。
- 5 项供源门槛测试通过：缺源码 ZIP、损坏二进制、换成其他二进制、漏 dav1d 源码、漏构建脚本都会拒绝。
- Rust all-targets：160 项库测试、21 项集成测试通过，3 项外部服务/真实网络测试忽略。
  音频兼容读取/跳转和 6 类视频转换/取消/原文件哈希检查均使用新的 FFmpeg。
- 前端 55 个模块语法/导入检查、42 项测试通过，Rust 格式检查通过。
- DLL 导入只有 Windows 系统库/API 集，不依赖 MSYS2 或 GCC DLL。
- FFmpeg 上游编译器警告、初次配置时补装 diffutils 的记录及 MSVC 信息性 linker warning 均保留；本次不是零警告构建。

Sonora 发布版本为 0.5.3，承接 0.5.2 的播放修复。完整包和更新包逐文件校验、空资料分发检查及
源码 ZIP 内外哈希验证由 scripts/qa-portable-package.py 完成。
现用资料迁移、备份位置、开始菜单、文件关联路径和旧版清理的实际结果，
保存在本机在用目录 release-manifest.json 及版本目录外的备份报告中，不写入公共分发 ZIP。
