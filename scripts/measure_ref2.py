from PIL import Image

img = Image.open(r"C:\Users\Administrator\Downloads\QQ_2026-12-10_14-05-30.png").convert("RGB")
W, H = img.size
px = img.load()
BG = (20, 20, 20)


def luma(c):
    return (c[0] * 299 + c[1] * 587 + c[2] * 114) // 1000


def bbox(x0, y0, x1, y1, thr=25):
    """区域内亮于 thr 的像素外接框（相对图片坐标）"""
    pts = []
    for y in range(y0, y1):
        for x in range(x0, x1):
            if luma(px[x, y]) > thr:
                pts.append((x, y))
    if not pts:
        return None
    xs = [p[0] for p in pts]
    ys = [p[1] for p in pts]
    return (min(xs), min(ys), max(xs), max(ys))


def hlines(x, y0, y1, thr=3):
    out = []
    prev = px[x, y0]
    for y in range(y0, y1):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            out.append((y, prev, c))
        prev = c
    return out


print("== 表格行分隔线（x=1000 列, thr=3）==")
for t in hlines(1000, 285, 780, 3):
    print(t)

print("\n== 侧栏导航项 / 品牌 / 歌单（x=30..190 区域分段 bbox）==")
for (y0, y1) in [(36, 100), (100, 150), (150, 210), (210, 270), (270, 330), (330, 390),
                 (390, 470), (470, 530), (530, 700), (700, 770)]:
    print((y0, y1), bbox(10, y0, 200, y1, 28))

print("\n== 页头 / 页签 / 工具条（主区）==")
print("音乐库标题", bbox(210, 60, 500, 110, 60))
print("导入按钮外框", bbox(1150, 55, 1320, 115, 30))
print("页签行", bbox(210, 130, 420, 185, 40))
print("计数 149 首", bbox(1200, 130, 1320, 185, 40))
print("下划线", bbox(210, 165, 280, 180, 60))
print("播放全部胶囊", bbox(210, 185, 360, 245, 26))
print("右侧图标组", bbox(1090, 190, 1320, 235, 40))

print("\n== 表头 ==")
print("表头文字", bbox(210, 255, 1322, 292, 40))

print("\n== 第 1 行 ==")
print("序号", bbox(220, 300, 260, 360, 40))
print("封面", bbox(262, 296, 320, 360, 26))
print("徽章+标题", bbox(316, 300, 900, 355, 40))
print("专辑", bbox(890, 300, 1150, 355, 40))
print("时长", bbox(1100, 300, 1180, 355, 40))

print("\n== 播放条 ==")
print("进度线左端", bbox(0, 775, 200, 795, 30))
print("进度线右端", bbox(1200, 775, 1322, 795, 30))
print("时间左", bbox(0, 775, 120, 800, 30))
print("封面", bbox(10, 795, 80, 862, 26))
print("标题", bbox(80, 795, 400, 840, 40))
print("传输按钮", bbox(560, 795, 800, 862, 40))
print("右侧图标", bbox(1040, 795, 1322, 862, 40))

print("\n== 颜色抽查 ==")
for (x, y, name) in [(10, 120, "侧栏底色"), (100, 130, "导航激活底"), (700, 350, "行底色"),
                     (5, 690, "侧栏分隔"), (700, 771, "播放条底"), (660, 826, "播放圆钮")]:
    print(name, (x, y), px[x, y])
