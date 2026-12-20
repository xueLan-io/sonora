import sys
from PIL import Image

img = Image.open(r"C:\Users\Administrator\Downloads\QQ_2026-12-10_14-05-30.png").convert("RGB")
W, H = img.size
print("size", W, H)
px = img.load()

def col(x, y):
    return px[x, y]

def luma(c):
    return (c[0] * 299 + c[1] * 587 + c[2] * 114) // 1000

# 1. 沿某列扫描，打印发生明显变化的位置
def scan_col(x, y0, y1, step=1, thr=6):
    prev = px[x, y0]
    out = []
    for y in range(y0, y1, step):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            out.append((y, prev, c))
        prev = c
    return out

def scan_row(y, x0, x1, thr=6):
    prev = px[x0, y]
    out = []
    for x in range(x0, x1):
        c = px[x, y]
        if abs(luma(c) - luma(prev)) > thr:
            out.append((x, prev, c))
        prev = c
    return out

print("\n--- 关键点颜色 ---")
for (x, y) in [(5, 400), (100, 400), (195, 400), (300, 400), (600, 60), (600, 80), (600, 300), (600, 700), (600, 760), (660, 700)]:
    print((x, y), col(x, y))

print("\n--- 侧栏右边界（y=400 行扫描 150..230）---")
for t in scan_row(400, 150, 240, 4):
    print(t)

print("\n--- 标题栏下边界（x=600 列扫描 0..80）---")
for t in scan_col(600, 0, 80, 4):
    print(t)

print("\n--- 播放条上边界（x=600 列扫描 640..862）---")
for t in scan_col(600, 640, 862, 2):
    print(t)

print("\n--- 表格分隔线（x=600 列扫描 280..680）---")
for t in scan_col(600, 280, 680, 1):
    print(t)
