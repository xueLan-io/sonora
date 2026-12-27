# Sonora 声屿：版权、内容权利与第三方组件

Sonora 原创代码与界面采用 MIT 许可（Copyright © 2026 雪岚 / xueLan-io）。第三方组件适用各自的许可；下列第三方声明不替代项目本身的 MIT 许可，也不授予音乐、歌词、封面或视频的使用权。

## 内容与联网

用户应对导入、下载、解密、编辑和导出的内容具有相应权限。音乐、歌词、封面和视频的权利属于原权利人；软件不提供媒体内容授权，不绕过 DRM，也不保证第三方服务持续可用。

本地播放和本地更新不需要联网。主动使用歌词、封面搜索时，会将歌名、艺术家等查询信息发送给相应服务；使用 DLNA 或 SMB 时会访问用户选择的局域网设备。下载的歌词、封面和个人资料存于本机。

## 主要第三方组件

* Tauri：MIT / Apache-2.0，桌面应用框架。
* Symphonia：MPL-2.0，原生音频解码。
* CPAL：Apache-2.0，音频设备与输出。
* Lofty：MIT / Apache-2.0，标签读取和写入。
* rusty-chromaprint 0.3.0：MIT，纯 Rust 的 Chromaprint 声纹指纹实现（库内“声纹指纹”功能）；其依赖 rubato（MIT）与 realfft / rustfft（MIT / Apache-2.0）。
* ebur128 0.1.11：MIT，纯 Rust 的 EBU R128 响度与真峰值实现（设置 → 播放「曲目响度分析」）；只在曲目缺少 ReplayGain/R128 标签时用于实测播放增益，结果存本地资料库、不改动音乐文件。传递依赖 dasp_frame / dasp_sample（MIT / Apache-2.0）等，完整清单见 licenses/DEPENDENCIES.json。
* AutoEq 十段曲线数据（内置 `src-tauri/assets/autoeq-fixedband.tsv.gz`）：MIT，Copyright 2018–2022 Jaakko Pasanen（jaakkopasanen/AutoEq）；许可文本见 `src-tauri/assets/AutoEq-LICENSE.txt`。取自其 `results/**/FixedBandEQ.txt` 的十段增益，由 `scripts/fetch-autoeq-data.py` 与 `scripts/build-autoeq-data.py` 生成；底层耳机频响测量来自 oratory1990、crinacle、Rtings 等第三方数据库，权利归各来源，内置条目保留测量来源标签。曲线为自动均衡结果，并非厂商官方设定。
* redb：MIT / Apache-2.0，本地资料库。
* rusqlite / SQLite：MIT / 公有领域，播放统计。
* Lucide 图标：ISC，部分图标继承原 Feather MIT 许可。
* 音质标识图标（`app/icons/quality/`）：Sonora 原创绘制，MIT 许可，见该目录 `LICENSE.txt`；24×24 网格与圆角徽章规范参考 MIT 许可的 Tabler Icons，未复制其图形。
* FFmpeg 8.1.3（独立可执行程序）：Sonora 受控构建，组合二进制按 GPL-3.0-or-later 分发；外部媒体库为 x264（GPL-2.0-or-later）和 dav1d 1.5.4（BSD-2-Clause）。完整对应源码原包、固定版本、无补丁声明、重建脚本、工具链及构建记录随同版本发行附件 `Sonora-<版本>-ffmpeg-source.zip` 提供（校验值同目录 `.sha256`），许可文本和二进制哈希在 media 目录，获取方式见 media/SOURCE-AVAILABILITY.md 与 media/SOURCES-EXTERNAL.md。当前运行组件不再来自 imageio/Gyan 预编译包。
* libmpv 视频内核（独立、可替换 DLL）：Sonora 受控 LGPL-2.1-or-later 构建，关闭 mpv GPL 代码以及 FFmpeg GPL、nonfree、version3 代码。静态依赖为 FFmpeg 8.1.3、dav1d 1.5.4、libplacebo 7.360.1（LGPL-2.1-or-later）、libass 0.17.4（ISC）、FreeType 2.14.1（FreeType License）、HarfBuzz 12.0.0（MIT 类许可）、FriBidi 1.0.16（LGPL-2.1-or-later）和 libiconv 1.18（库部分 LGPL-2.1-or-later）；GCC 运行时适用运行时例外。完整源码原包、原许可、固定哈希、构建脚本与实际配置随同版本发行附件 `Sonora-<版本>-libmpv-source.zip` 提供（校验值同目录 `.sha256`）。可更换 ABI 兼容的 media/libmpv-2.dll，允许为调试该库修改而进行必要的逆向工程；详见 media/VIDEO-SOURCE-AVAILABILITY.md。
* QQKWK 本地解密后台（可选外置组件）：GPLv3，及其 Python/第三方依赖各自许可证。该组件不在核心仓库内，仅随含解密功能的发行版提供；代码和构建脚本随 qkkdecrypt-source.zip 提供，许可证见 qkkdecrypt/LICENSE-GPLv3.txt、qkkdecrypt/licenses 和 NOTICE.md。发行版未包含 qkkdecrypt 目录时，上述文件不存在，解密入口会自动降级提示。

Wallpaper Engine 壁纸导入功能只读取用户本地壁纸目录中的 `project.json` 与入口文件，未复制或链接任何第三方项目源码。设计边界参考了 MIT 许可的 WallForge、paperforge、rpaper 与 MIT/Apache-2.0 双许可的 Diorama；GPL-3.0 的 linux-wallpaperengine、open-wallpaper-engine、pkg_parser 等实现被主动规避，未引入分发。详见 `docs/硬件加速与动态壁纸决策记录.md`。

本清单仅列主要组件。精确版本、许可证表达式、仓库和已收集的许可文本见 licenses/DEPENDENCIES.json 及各组件目录；texts 为空的组件保留上游 Cargo.toml / README 声明，仍需补齐许可文本。清单包含构建和其他平台依赖，并不表示它们全部链接在 Windows 程序中。MPL、GPL 等组件的修改和再分发必须遵守各自条款。FFmpeg 通过独立进程进行本地文件兼容处理，没有与主程序链接。

## 许可文本与源码来源

第三方许可证中的版权、授权、免责声明和源代码义务继续有效。完整文本优先于这里的中文说明。FFmpeg 与 libmpv 的对应源代码和构建材料随同版本发行附件（`Sonora-<版本>-ffmpeg-source.zip` / `Sonora-<版本>-libmpv-source.zip`）提供，读取及重建方式见 media/SOURCE-AVAILABILITY.md、media/VIDEO-SOURCE-AVAILABILITY.md 和 media/SOURCES-EXTERNAL.md；完整便携包与本地更新包都保留这些说明文件。此供源材料只覆盖该 FFmpeg 组合构建与 libmpv 构建，不代表整个 Sonora 或其他组件的许可审计已完成。再次分发或修改第三方组件时应继续遵守其适用条款。

视频 DLL 的供源材料与独立 FFmpeg 程序分别对应；上游原型 SDK 不进入正式便携包。FreeType 版权：Copyright © 1996–2025 The FreeType Project (www.freetype.org)，保留完整 FreeType License。其余组件版权和完整条款保留于对应源码原包。构建期 Python/Jinja 和 Vulkan 头文件仅用于生成代码或接口声明，构建工具版本见视频源码包中的 toolchain.txt。

本软件按现状提供。第三方服务、媒体编码、系统组件和设备差异可能影响使用；格式列表不是对每个同扩展名文件的播放保证。

## 联系与反馈

作者：雪岚（xueLan-io）。B 站：雪岚XueLan；邮箱：1837150280@qq.com。版权、许可或内容权利相关问题可通过以上渠道反馈。
