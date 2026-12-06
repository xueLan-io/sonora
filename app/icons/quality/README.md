# Sonora 音质 / 画质标识图标（原创 · MIT）

两套徽章**互不混用**：音质用软件实测的语义色，画质用蓝色系。图形均为 Sonora 原创绘制，许可见 `LICENSE.txt`。

规格：24×24 网格、圆角外框；字标用 `textLength` 锁定总宽度，所有档位字母大小与字距一致；颜色内嵌，`<img>` 直接显示，CSS 可覆盖。

## 音质配色依据（不是臆造的衰减色阶）

| 参考软件 | 实际用色 |
|---|---|
| **Music Assistant**（开源） | 浅绿=高品质有损(≥256kbps)，绿=无损，青=Hi-Res，橙=低质 |
| **TIDAL** | 灰=Low，青=HiFi，**橙=MAX/MQA**，金/青=高解析 |
| **Apple Music** | 银灰 `#8E8E93`=Lossless，**金 `#D4A857`=Dolby Atmos** |
| **QQ 音乐** | HiRes **小金标** |

据此定色：**灰=标准 → 浅绿=高品质有损 → 绿=无损 → 青=超品质 → 橙=特殊高解析格式 → 金=Hi-Res/顶级**。绿色代表无损、金色代表高规格、橙色代表特殊格式，都是用户已有认知，不靠单纯明度衰减。

## 音质套 `audio/`（高 → 低）

| 档位 | 字标 | 颜色 | 依据 |
|---|---|---|---|
| VIP / 臻品 | VIP | 浓金 `#FFB300` | 顶级 |
| Hi-Res Gold | HR + 星 | 亮金 `#FFD166` | 小金标升级 |
| Hi-Res | HR + 双线 | 金 `#D4A857` | QQ 音乐小金标 / Apple Atmos 金 |
| MQA | MQA | 亮橙 `#FF8C42` | TIDAL MAX/MQA 橙 |
| DSD | DSD | 橙 `#F5A524` | 特殊高解析格式 |
| SQ | SQ | 青 `#00C2D1` | Music Assistant Hi-Res 青 |
| Lossless | L + 波形 | 深绿 `#2DBE72` | 无损绿系 |
| FLAC | FL | 绿 `#34C759` | 无损绿系 |
| HQ | HQ | 浅绿 `#A8D93C` | 高品质有损浅绿 |
| Normal | STD | 银灰 `#8E8E93` | Apple Lossless 银 / TIDAL Low 灰 |

## 画质套 `video/`（低 → 高，蓝色系）

| HD | FHD | 2K | 4K | 8K |
|---|---|---|---|---|
| `#8BA3BE` | `#5B8FD6` | `#3D8BFF` | `#22B8E6` | `#7DD3FC` |

`quality.svg` 含两套全部 symbol。

## 用法

```html
<img src="./icons/quality/audio/quality-hires.svg" width="18" height="18" alt="Hi-Res">
<img src="./icons/quality/video/video-4k.svg" width="18" height="18" alt="4K">
```

```html
<svg viewBox="0 0 24 24" width="18" height="18">
  <use href="./icons/quality/quality.svg#quality-hires"></use>
</svg>
```

CSS 改色（presentation attribute 可被 CSS 覆盖）：

```css
.quality-hires { stroke: var(--c); fill: var(--c); }
```

## 重新生成

```bash
node scripts/gen-quality-icons.mjs
```

改脚本里的 `AUDIO` / `VIDEO` 数组即可增删档位或换色。设计参考 Tabler Icons（MIT，24×24 网格与圆角徽章规范），未复制第三方图形。
