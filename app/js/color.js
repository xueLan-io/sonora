// Cover palettes stay local to the listening page. Contrast uses linear sRGB.
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
export function rgbToHex({ r, g, b }) {
  return (
    "#" +
    [r, g, b]
      .map((v) =>
        Math.round(clamp(v, 0, 255))
          .toString(16)
          .padStart(2, "0"),
      )
      .join("")
  );
}
export function luminance(color) {
  const rgb =
    typeof color === "string"
      ? color.match(/[a-f\d]{2}/gi).map((v) => parseInt(v, 16))
      : [color.r, color.g, color.b];
  const c = rgb.map((v) => {
    v /= 255;
    return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
  });
  return c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
}
export function contrast(a, b) {
  const x = luminance(a),
    y = luminance(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}
export function rgbToHsl({ r, g, b }) {
  r /= 255;
  g /= 255;
  b /= 255;
  const max = Math.max(r, g, b),
    min = Math.min(r, g, b),
    d = max - min,
    l = (max + min) / 2;
  let h = 0,
    s = 0;
  if (d) {
    s = d / (1 - Math.abs(2 * l - 1));
    h =
      (max === r
        ? ((g - b) / d + 6) % 6
        : max === g
          ? (b - r) / d + 2
          : (r - g) / d + 4) / 6;
  }
  return { h, s, l };
}
export function hslToRgb({ h, s, l }) {
  const f = (n) => {
    const k = (n + h * 12) % 12,
      a = s * Math.min(l, 1 - l);
    return 255 * (l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1)));
  };
  return { r: f(0), g: f(8), b: f(4) };
}
// Oklab distance avoids RGB's unequal treatment of bright greens and dark blues.
function oklab({r,g,b}) {
  const linear = value => value <= 10.31475 ? value / 3294.6 : ((value / 255 + .055) / 1.055) ** 2.4;
  r = linear(r); g = linear(g); b = linear(b);
  const l = Math.cbrt(.4122214708*r + .5363325363*g + .0514459929*b);
  const m = Math.cbrt(.2119034982*r + .6806995451*g + .1073969566*b);
  const s = Math.cbrt(.0883024619*r + .2817188376*g + .6299787005*b);
  return [.2104542553*l + .793617785*m - .0040720468*s,
    1.9779984951*l - 2.428592205*m + .4505937099*s,
    .0259040371*l + .7827717662*m - .808675766*s];
}
// OKLab 逆变换：给感知空间的 L/a/b（或 LCH）拿回 sRGB。浅色场景的色感
// 在 HSL 高亮度区会被稀释（l≈.94 时色相感知趋零），改用 chroma 直接控制。
function oklabToRgb([L, a, b]) {
  const l_ = L + .3963377774 * a + .2158037573 * b,
    m_ = L - .1055613458 * a - .0638541728 * b,
    s_ = L - .0894841775 * a - 1.2914855480 * b;
  const l = l_ ** 3, m = m_ ** 3, s = s_ ** 3;
  const linear = [
    4.0767416621 * l - 3.3077115913 * m + .2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - .3413193965 * s,
    -.0041960863 * l - .7034186147 * m + 1.7076147010 * s,
  ];
  const gamma = (v) => {
    v = clamp(v, 0, 1);
    return 255 * (v <= .0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - .055);
  };
  return { r: gamma(linear[0]), g: gamma(linear[1]), b: gamma(linear[2]) };
}
// 封面色 → 感知色相/色度。后续浅色输出统一走 LCH，保证不同封面在浅色下的区分度。
function okTone(rgb) {
  const [L, a, b] = oklab(rgb);
  return { L, C: Math.hypot(a, b), h: Math.atan2(b, a) };
}
function lchHex({ L, C, h }) {
  return rgbToHex(oklabToRgb([L, C * Math.cos(h), C * Math.sin(h)]));
}

export function representativeColor(data) {
  const bins = new Map();
  for (let i=0; i+3<data.length; i+=4) {
    const weight = data[i+3] / 255;
    if (weight < .1) continue;
    const [r,g,b] = [data[i],data[i+1],data[i+2]];
    const key = `${r>>4},${g>>4},${b>>4}`;
    const acc = bins.get(key) || {w:0,r:0,g:0,b:0};
    acc.w += weight; acc.r += r*weight; acc.g += g*weight; acc.b += b*weight;
    bins.set(key, acc);
  }
  const points = [...bins.values()].map(p=>{
    const color = {r:p.r/p.w,g:p.g/p.w,b:p.b/p.w};
    return {...color,w:p.w,lab:oklab(color)};
  });
  if (!points.length) return null;
  const distance = (a,b) => a.lab.reduce((sum,v,i)=>sum+(v-b.lab[i])**2,0);
  const centers = [{...points.reduce((a,b)=>a.w>=b.w?a:b)}];
  while (centers.length < Math.min(5, points.length)) {
    const candidate = points.reduce((best,p)=>{
      const score = p.w*Math.min(...centers.map(c=>distance(p,c)));
      return score>best.score ? {point:p,score} : best;
    },{point:null,score:0});
    if (!candidate.point) break;
    centers.push({...candidate.point});
  }
  let clusters;
  for (let iteration=0; iteration<10; iteration++) {
    clusters = centers.map(()=>({w:0,r:0,g:0,b:0}));
    for (const p of points) {
      let index=0;
      centers.forEach((c,i)=>{if(distance(p,c)<distance(p,centers[index]))index=i;});
      const acc=clusters[index];acc.w+=p.w;acc.r+=p.r*p.w;acc.g+=p.g*p.w;acc.b+=p.b*p.w;
    }
    clusters.forEach((p,i)=>{
      if (!p.w) return;
      const color={r:p.r/p.w,g:p.g/p.w,b:p.b/p.w};
      centers[i]={...color,lab:oklab(color)};
    });
  }
  // Merge perceptually adjacent shades before measuring area coverage.
  const families=[];
  clusters.forEach((p,i)=>{
    if (!p.w) return;
    const family=families.find(f=>distance(f,centers[i])<.008);
    if (family) {
      for (const key of ['r','g','b']) family[key]=(family[key]*family.w+centers[i][key]*p.w)/(family.w+p.w);
      family.w+=p.w;family.lab=oklab(family);
    } else families.push({...centers[i],w:p.w});
  });
  const winner=families.reduce((a,b)=>a.w>=b.w?a:b);
  return {r:winner.r,g:winner.g,b:winner.b};
}
export function listeningPalette(rgb, mode = "dark") {
  const dark = mode !== "light",
    hsl = rgb ? rgbToHsl(rgb) : { h: 0, s: 0, l: 0 };
  const color = (l) =>
    rgbToHex(hslToRgb({ h: hsl.h, s: Math.min(hsl.s * .85, 0.58), l }));
  const bg = color(dark ? 0.12 : 0.95),
    surface = color(dark ? 0.14 : 0.99),
    hover = color(dark ? 0.19 : 0.91);
  const text = dark ? "#e0e0e0" : "#212121",
    secondary = dark ? "#a9a9a9" : "#616161";
  let controlLightness = dark ? 0.58 : 0.34,
    control = color(controlLightness);
  const onControl = dark ? "#141414" : "#eeeeee";
  while (contrast(control, onControl) < (dark ? 5 : 4.5)) {
    controlLightness += dark ? 0.01 : -0.01;
    control = color(controlLightness);
  }
  return {
    bg,
    surface,
    hover,
    text,
    secondary,
    control,
    primary: dark ? "#d5d5d5" : "#383838",
    onPrimary: dark ? "#252525" : "#f2f2f2",
    onControl,
    glow: rgbToHex(hslToRgb({h:hsl.h,s:Math.min(hsl.s*.8,.6),l:dark?.32:.76})),
  };
}

// The dominant family remains authoritative; a substantial contrasting family
// adds a second tone without letting a tiny logo recolor a monochrome album.
export function coverTones(data) {
  const primary = representativeColor(data);
  if (!primary) return null;
  const base = oklab(primary), pixels = [], total = data.length / 4;
  for (let i = 0; i + 3 < data.length; i += 4) {
    if (data[i + 3] < 128) continue;
    const color = { r: data[i], g: data[i + 1], b: data[i + 2] };
    const distance = oklab(color).reduce((sum, v, j) => sum + (v - base[j]) ** 2, 0);
    if (distance > .025 && rgbToHsl(color).s > .18) pixels.push(data[i], data[i + 1], data[i + 2], data[i + 3]);
  }
  return { primary, secondary: pixels.length / 4 >= total * .12 ? representativeColor(pixels) : primary };
}

export function scenePalette(tones, mode = "dark") {
  const palette = listeningPalette(tones?.primary, mode);
  const dark = mode !== "light";
  const hsl = tones?.secondary ? rgbToHsl(tones.secondary) : { h: 0, s: 0 };
  const tone = tones?.primary ? rgbToHsl(tones.primary) : { h: 0, s: 0 };
  const color = (source, saturation, lightness) => {
    const at = l => rgbToHex(hslToRgb({ h: source.h, s: Math.min(source.s * saturation, .62), l }));
    let value = at(lightness);
    // Keep the cover hue; adjust brightness only when a vivid family hurts reading.
    while (contrast(dark ? "#f5f5f5" : "#212121", value) < 4.8 || contrast(dark ? "#d0d0d0" : "#555555", value) < 3.2) {
      lightness += dark ? -.01 : .01;
      value = at(clamp(lightness, 0, 1));
    }
    return value;
  };
  if (dark) {
    return { ...palette,
      bg: color(tone, .78, .23),
      surface: color(tone, .55, .20),
      hover: color(tone, .55, .27),
      text: "#f5f5f5",
      secondary: "#d0d0d0",
      control: "#d5d5d5",
      soft: color(hsl, .7, .30),
      accent: "#e0e0e0",
      lyric: "#f5f5f5",
      record: rgbToHex(hslToRgb({ h: tone.s > .08 ? tone.h : hsl.h, s: Math.min(Math.max(tone.s, hsl.s) * 1.18, .7), l: .64 })),
    };
  }
  // 浅色（绢本淡彩）：HSL 高亮度区色感被稀释（l≈.94 时色相感知趋零，两首
  // 歌都发白），改走 OKLCH 用 chroma 直接控色——封面的感知色度/色相差在浅色
  // 下仍可分辨；对比不足时逐级收色度（保留 hue），而不是把亮度推向更白。
  const ink = okTone(tones?.primary || { r: 128, g: 128, b: 128 });
  const wash = okTone(tones?.secondary || tones?.primary || { r: 128, g: 128, b: 128 });
  // 对比不足时逐级收色度（保留 hue）；入参与返回值统一走感知 tone 对象。
  const readable = (tone) => {
    tone = { ...tone };
    let hex = lchHex(tone);
    for (let guard = 0; guard < 8 && (contrast("#212121", hex) < 4.8 || contrast("#555555", hex) < 3.2); guard++) {
      tone.C *= .78;
      hex = lchHex(tone);
    }
    return hex;
  };
  const bg = readable({ L: .945, C: Math.min(ink.C * .55, .028), h: ink.h });
  return { ...palette,
    bg,
    surface: lchHex({ L: .985, C: Math.min(ink.C * .35, .016), h: ink.h }),
    hover: lchHex({ L: .90, C: Math.min(ink.C * .5, .024), h: ink.h }),
    text: palette.text,
    secondary: "#555555",
    control: "#383838",
    soft: lchHex({ L: .86, C: Math.min(wash.C * .9, .075), h: wash.h }),
    accent: "#383838",
    lyric: "#212121",
    glow: lchHex({ L: .82, C: Math.min(ink.C * .6, .04), h: ink.h }),
    record: rgbToHex(hslToRgb({ h: tone.s > .08 ? tone.h : hsl.h, s: Math.min(Math.max(tone.s, hsl.s) * 1.18, .7), l: .5 })),
  };
}
