from PIL import Image

img = Image.open(r"C:\Users\Administrator\Downloads\QQ_2026-12-10_14-05-30.png").convert("RGB")
px = img.load()
W, H = img.size


def luma(c):
    return (c[0] * 299 + c[1] * 587 + c[2] * 114) // 1000


def scan(x, y0, y1, thr=2):
    prev = px[x, y0]
    for y in range(y0, y1):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            print((y, prev, c))
        prev = c


def scanrow(y, x0, x1, thr=2):
    prev = px[x0, y]
    for x in range(x0, x1):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            print((x, prev, c))
        prev = c


print("== 侧栏竖直结构（x=100，36..790）==")
scan(100, 36, 790, 3)

print("\n== 侧栏横向（y=120 导航行）==")
scanrow(120, 0, 210, 3)

print("\n== 播放条竖向（x=90 封面列，760..862）==")
scan(90, 760, 862, 3)

print("\n== 播放条横向（y=826 传输行）==")
scanrow(826, 0, 1322, 6)

print("\n== 进度线厚度（x=200 竖向 775..800）==")
scan(200, 775, 800, 2)

print("\n== 颜色 ==")
for (x, y, n) in [(660, 826, "播放圆"), (640, 806, "圆上缘"), (300, 783, "进度填充"),
                  (900, 783, "进度轨道"), (274, 310, "封面角"), (330, 318, "徽章底"),
                  (100, 128, "导航底"), (60, 128, "导航图标"), (1120, 226, "工具图标")]:
    print(n, (x, y), px[x, y])
