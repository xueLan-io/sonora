export const VIDEO_EXTENSIONS = new Set("mp4 m4v webm mkv mov avi wmv flv f4v ts mts m2ts m2v mpeg mpg vob ogv 3gp 3g2 asf rm rmvb divx mxf".split(" "));
export function mediaKind(path) {
  const ext = String(path).split(/[.]/u).at(-1).toLowerCase();
  return VIDEO_EXTENSIONS.has(ext) ? "video" : ["srt", "ass"].includes(ext) ? "subtitle" : "audio";
}
export function clampTime(value, duration) {
  return Math.max(0, Math.min(Number.isFinite(duration) && duration > 0 ? Math.max(0, duration - .02) : Infinity, Number(value) || 0));
}
export function seekFromPointer(x, rect, duration) {
  return Math.max(0, Math.min(1, (x - rect.left) / Math.max(1, rect.width))) * Math.max(0, duration || 0);
}
export function videoShortcut(event) {
  if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey || event.target?.closest?.("input,textarea,select,button,[contenteditable=true],[role=slider],[role=menu]")) return null;
  return ({Space:["toggle"],ArrowLeft:["seek",-5],ArrowRight:["seek",5],ArrowUp:["volume",.05],ArrowDown:["volume",-.05]})[event.code] || null;
}
export function bufferedSegments(ranges, duration) {
  if (!(duration > 0)) return [];
  return ranges.filter(([start,end])=>Number.isFinite(start)&&Number.isFinite(end)&&end>start)
    .map(([start,end])=>({left:Math.max(0,Math.min(100,start/duration*100)),width:Math.max(0,(Math.min(duration,end)-Math.max(0,start))/duration*100)})).filter(s=>s.width>0);
}
