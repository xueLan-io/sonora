// 生成测试用音频文件：WAV（PCM 正弦）+ RIFF INFO 标签 + 外挂 LRC
import { writeFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const outDir = process.argv[2] || fileURLToPath(new URL("../artifacts/qa-music/", import.meta.url));
mkdirSync(outDir, { recursive: true });

const SAMPLE_RATE = 44100;

function writeStr(buf, offset, str) {
  for (let i = 0; i < str.length; i++) buf.writeUInt8(str.charCodeAt(i), offset + i);
  return offset + str.length;
}

function chunk(id, data) {
  const header = Buffer.alloc(8);
  writeStr(header, 0, id);
  header.writeUInt32LE(data.length, 4);
  const padded = data.length % 2 === 1 ? Buffer.concat([data, Buffer.from([0])]) : data;
  return Buffer.concat([header, padded]);
}

function infoChunk(tags) {
  // LIST INFO with INAM/IART/IPRD/IGNR/ICRD
  let body = Buffer.from("INFO", "ascii");
  const entries = [
    ["INAM", tags.title],
    ["IART", tags.artist],
    ["IPRD", tags.album],
    ["IGNR", tags.genre],
    ["ICRD", String(tags.year ?? "")],
  ];
  for (const [id, value] of entries) {
    if (!value) continue;
    const data = Buffer.from(`${value}\0`, "utf8");
    body = Buffer.concat([body, chunk(id, data)]);
  }
  return chunk("LIST", body);
}

/** 生成带标签的 WAV：多段正弦叠加，避免听起来太单调 */
function makeWav(path, tags, seconds) {
  const frames = Math.floor(seconds * SAMPLE_RATE);
  const data = Buffer.alloc(frames * 2 * 2); // 16-bit 立体声
  const baseFreq = tags.freq ?? 220;
  for (let i = 0; i < frames; i++) {
    const t = i / SAMPLE_RATE;
    // 主音 + 五度 + 八度，带缓慢起伏
    const l =
      Math.sin(2 * Math.PI * baseFreq * t) * 0.3 +
      Math.sin(2 * Math.PI * baseFreq * 1.5 * t) * 0.15 +
      Math.sin(2 * Math.PI * baseFreq * 2 * t) * 0.1 * (0.5 + 0.5 * Math.sin(t * 0.7));
    const r =
      Math.sin(2 * Math.PI * baseFreq * t + 0.4) * 0.3 +
      Math.sin(2 * Math.PI * baseFreq * 1.5 * t + 0.2) * 0.15;
    data.writeInt16LE(Math.round(l * 30000), i * 4);
    data.writeInt16LE(Math.round(r * 30000), i * 4 + 2);
  }
  const fmt = Buffer.alloc(16);
  fmt.writeUInt16LE(1, 0); // PCM
  fmt.writeUInt16LE(2, 2); // 声道
  fmt.writeUInt32LE(SAMPLE_RATE, 4);
  fmt.writeUInt32LE(SAMPLE_RATE * 4, 8); // 字节率
  fmt.writeUInt16LE(4, 12); // 块对齐
  fmt.writeUInt16LE(16, 14); // 位深

  const riffSize =
    4 + chunk("fmt ", fmt).length + chunk("data", data).length + infoChunk(tags).length;
  const header = Buffer.alloc(12);
  writeStr(header, 0, "RIFF");
  header.writeUInt32LE(riffSize, 4);
  writeStr(header, 8, "WAVE");

  writeFileSync(
    path,
    Buffer.concat([header, chunk("fmt ", fmt), infoChunk(tags), chunk("data", data)]),
  );
}

function makeLrc(path, lines) {
  const text = lines
    .map(([time, text]) => {
      const m = Math.floor(time / 60);
      const s = (time % 60).toFixed(2).padStart(5, "0");
      return `[${String(m).padStart(2, "0")}:${s}]${text}`;
    })
    .join("\n");
  writeFileSync(path, `[ti:测试歌曲]\n[ar:测试艺术家]\n[al:测试专辑]\n${text}\n`);
}

const tracks = [
  { file: "01-夜曲.wav", title: "夜曲", artist: "周杰伦", album: "十一月的萧邦", genre: "Pop", year: 2005, freq: 262, sec: 8 },
  { file: "02-稻香.wav", title: "稻香", artist: "周杰伦", album: "魔杰座", genre: "Pop", year: 2008, freq: 294, sec: 7 },
  { file: "03-Billie Jean.wav", title: "Billie Jean", artist: "Michael Jackson", album: "Thriller", genre: "Pop", year: 1982, freq: 233, sec: 9 },
  { file: "04-Hotel California.wav", title: "Hotel California", artist: "Eagles", album: "Hell Freezes Over", genre: "Rock", year: 1994, freq: 196, sec: 10 },
  { file: "05-Take Five.wav", title: "Take Five", artist: "Dave Brubeck", album: "Time Out", genre: "Jazz", year: 1959, freq: 175, sec: 6 },
  { file: "06-Canon in D.wav", title: "Canon in D", artist: "Pachelbel", album: "Classical Essentials", genre: "Classical", year: 1690, freq: 330, sec: 11 },
];

for (const t of tracks) {
  makeWav(join(outDir, t.file), t, t.sec);
  console.log("written", t.file);
}

// 外挂 LRC（与第一首同主名）
makeLrc(join(outDir, "01-夜曲.lrc"), [
  [0, "（前奏）"],
  [1.5, "夜色轻轻滑过指尖"],
  [3, "音符在空气里跳跃"],
  [5, "为你弹奏夜曲的第四章"],
  [7, "纪念这段安静的时光"],
]);

console.log("done ->", outDir);
