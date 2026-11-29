// 生成 Sonora 应用图标：32/128/256 PNG + 多尺寸 ICO
// 纯 Node 实现：zlib 压缩 PNG IDAT，手写 CRC32 与 ICO 容器
import { deflateSync } from "node:zlib";
import { writeFileSync, mkdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const outDir = join(__dirname, "..", "src-tauri", "icons");
mkdirSync(outDir, { recursive: true });

// ---------- CRC32 ----------
const crcTable = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();
function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

// ---------- PNG ----------
function pngChunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const typeBuf = Buffer.from(type, "ascii");
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])));
  return Buffer.concat([len, typeBuf, data, crcBuf]);
}
function encodePNG(width, height, rgba) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // color type RGBA
  const raw = Buffer.alloc(height * (1 + width * 4));
  for (let y = 0; y < height; y++) {
    raw[y * (1 + width * 4)] = 0;
    rgba.copy(raw, y * (1 + width * 4) + 1, y * width * 4, (y + 1) * width * 4);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw, { level: 9 })),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

// ---------- 画布 ----------
function makeCanvas(size) {
  const data = Buffer.alloc(size * size * 4);
  const set = (x, y, r, g, b, a) => {
    if (x < 0 || y < 0 || x >= size || y >= size) return;
    const i = (y * size + x) * 4;
    // alpha 混合
    const sa = a / 255;
    data[i] = Math.round(r * sa + data[i] * (1 - sa));
    data[i + 1] = Math.round(g * sa + data[i + 1] * (1 - sa));
    data[i + 2] = Math.round(b * sa + data[i + 2] * (1 - sa));
    data[i + 3] = Math.min(255, data[i + 3] + a);
  };
  return { size, set, data };
}

function drawIcon(size) {
  const data = Buffer.alloc(size * size * 4);
  const rounded = (x,y,cx,cy,w,h,r) => {
    const dx=Math.max(Math.abs(x-cx)-w/2+r,0), dy=Math.max(Math.abs(y-cy)-h/2+r,0);
    return dx*dx+dy*dy <= r*r && Math.abs(x-cx)<=w/2 && Math.abs(y-cy)<=h/2;
  };
  const heights=[.22,.44,.62,.44,.22];
  for(let y=0;y<size;y++) for(let x=0;x<size;x++) {
    let r=0,g=0,b=0,a=0;
    for(let sy=0;sy<4;sy++) for(let sx=0;sx<4;sx++) {
      const px=(x+(sx+.5)/4)/size, py=(y+(sy+.5)/4)/size;
      if(!rounded(px,py,.5,.5,.96,.96,.235)) continue;
      let color=[31,33,35];
      if(heights.some((h,i)=>rounded(px,py,.22+i*.14,.5,.064,h,.032))) color=[231,196,130];
      r+=color[0]; g+=color[1]; b+=color[2]; a++;
    }
    const i=(y*size+x)*4;
    if(a) {data[i]=r/a;data[i+1]=g/a;data[i+2]=b/a;data[i+3]=Math.round(a/16*255);}
  }
  return data;
}

// ---------- ICO ----------
function encodeICO(pngs) {
  // pngs: [{size, data}]
  const count = pngs.length;
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(count, 4);
  let offset = 6 + count * 16;
  const entries = [];
  const blobs = [];
  for (const p of pngs) {
    const e = Buffer.alloc(16);
    e[0] = p.size >= 256 ? 0 : p.size;
    e[1] = p.size >= 256 ? 0 : p.size;
    e[2] = 0;
    e[3] = 0;
    e.writeUInt16LE(1, 4);
    e.writeUInt16LE(32, 6);
    e.writeUInt32LE(p.data.length, 8);
    e.writeUInt32LE(offset, 12);
    entries.push(e);
    blobs.push(p.data);
    offset += p.data.length;
  }
  return Buffer.concat([header, ...entries, ...blobs]);
}

const png32 = encodePNG(32, 32, drawIcon(32));
const png128 = encodePNG(128, 128, drawIcon(128));
const png256 = encodePNG(256, 256, drawIcon(256));
const png16 = encodePNG(16, 16, drawIcon(16));
const png48 = encodePNG(48, 48, drawIcon(48));

writeFileSync(join(outDir, "32x32.png"), png32);
writeFileSync(join(outDir, "128x128.png"), png128);
writeFileSync(join(outDir, "128x128@2x.png"), png256);
writeFileSync(join(outDir, "icon.ico"), encodeICO([
  { size: 16, data: png16 },
  { size: 32, data: png32 },
  { size: 48, data: png48 },
  { size: 128, data: png128 },
  { size: 256, data: png256 },
]));
console.log("icons written to", outDir);
