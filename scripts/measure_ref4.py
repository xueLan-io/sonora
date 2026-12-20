from PIL import Image

img = Image.open(r"C:\Users\Administrator\Downloads\QQ_2026-12-10_14-05-30.png").convert("RGB")
px = img.load()
W, H = img.size


def luma(c):
    return (c[0] * 299 + c[1] * 587 + c[2] * 114) // 1000


def scan(x, y0, y1, thr=3, label=""):
    print(f"-- col x={x} {label}")
    prev = px[x, y0]
    for y in range(y0, y1):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            print("  ", y, prev, c)
        prev = c


def scanrow(y, x0, x1, thr=3, label=""):
    print(f"-- row y={y} {label}")
    prev = px[x0, y]
    for x in range(x0, x1):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            print("  ", x, prev, c)
        prev = c


scan(188, 100, 770, 3, "侧栏胶囊右缘")
scan(1310, 285, 768, 2, "表格分隔线")
scanrow(830, 540, 820, 5, "传输按钮")
scanrow(820, 1040, 1322, 5, "右侧图标")
scanrow(783, 0, 60, 4, "进度线起点")
print("badge 采样:")
for y in range(310, 332, 3):
    for x in range(318, 348, 4):
        c = px[x, y]
        if c[1] > c[0] + 10:
            print("  greenish", (x, y), c)
print("play circle 采样:")
for y in range(800, 850, 6):
    print("  ", y, [px[x, y] for x in range(630, 700, 12)])
