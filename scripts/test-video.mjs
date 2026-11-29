import { test } from "node:test";
import assert from "node:assert/strict";
import { mediaKind,clampTime,seekFromPointer,videoShortcut,bufferedSegments } from "../app/js/video-math.js";
import { VideoTransport } from "../app/js/video-transport.js";
const snapshot=(values={})=>({session:"one",revision:1,paused:true,position:10,duration:30,volume:.8,muted:false,speed:1,...values});
const delay=ms=>new Promise(resolve=>setTimeout(resolve,ms));
test("shell/drop classification keeps ASS and MKV out of audio import",()=>{
  for(const path of ["D:/电影.MKV","D:/video.M2TS","D:/file.webm"])assert.equal(mediaKind(path),"video");
  for(const path of ["D:/字幕.ASS","D:/subtitle.srt"])assert.equal(mediaKind(path),"subtitle");
  assert.equal(mediaKind("D:/song.LRC"),"audio");
});
test("seek clamps to target duration and buffer ranges are bounded",()=>{
  assert.equal(clampTime(45,30),29.98);assert.equal(clampTime(-5,30),0);
  assert.equal(seekFromPointer(250,{left:100,width:100},30),30);
  assert.equal(seekFromPointer(0,{left:100,width:100},30),0);
  const segments=bufferedSegments([[-5,10],[25,40],[40,50],[NaN,20]],30);
  assert.equal(segments.length,2);assert.equal(segments[0].left,0);
  assert.ok(Math.abs(segments[0].width-100/3)<1e-9);
  assert.ok(Math.abs(segments[1].left-250/3)<1e-9&&Math.abs(segments[1].width-50/3)<1e-9);
});
test("shortcuts respect input focus, modifiers and already handled events",()=>{
  assert.deepEqual(videoShortcut({code:"Space"}),["toggle"]);
  assert.deepEqual(videoShortcut({code:"ArrowUp"}),["volume",.05]);
  for(const event of [{code:"Space",defaultPrevented:true},{code:"ArrowLeft",ctrlKey:true},{code:"ArrowRight",target:{closest:()=>true}}])assert.equal(videoShortcut(event),null);
});
test("video transport rejects stale revisions and prior sessions",()=>{
  const seen=[];const transport=new VideoTransport(snapshot(),s=>seen.push(s.revision),()=>{},()=>{},async()=>{});
  transport.accept(snapshot({revision:3,position:15}));transport.accept(snapshot({revision:2,position:1}));transport.accept(snapshot({session:"old",revision:100}));
  assert.equal(transport.currentTime,15);assert.deepEqual(seen,[3]);transport.dispose();
  transport.accept(snapshot({revision:4}));assert.deepEqual(seen,[3]);
});
test("volume drag remains optimistic during stale native replies and coalesces writes",async()=>{
  const calls=[];const transport=new VideoTransport(snapshot(),()=>{},()=>{},()=>{},async c=>{calls.push(c);await delay(15);return snapshot({revision:4,volume:c.action==="volume"?c.value:.8});});
  transport.volume=.3;transport.volume=.4;transport.accept(snapshot({revision:2,volume:.8}));assert.equal(transport.volume,.4);
  await delay(100);assert.equal(transport.volume,.4);assert.equal(calls.filter(c=>c.action==="volume").length,1);transport.dispose();
});
test("seek preview survives an early reply until the native clock reaches the target",async()=>{
  const transport=new VideoTransport(snapshot(),()=>{},()=>{},()=>{},async()=>snapshot({revision:2,position:10,seeking:true}));
  transport.currentTime=22;await delay(0);assert.equal(transport.currentTime,22);
  transport.currentTime=25;await delay(0);transport.accept(snapshot({revision:3,position:22}));assert.equal(transport.currentTime,25);
  transport.accept(snapshot({revision:4,position:25}));assert.equal(transport.pendingSeek,null);assert.equal(transport.currentTime,25);transport.dispose();
});
