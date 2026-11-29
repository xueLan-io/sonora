import { test } from "node:test";
import assert from "node:assert/strict";
import { lineTiming, wordProgress, lyricPosition, lyricSeek } from "../app/js/lyric-timing.js";
import { candidateRating, qualityRating } from "../app/js/lyric-quality.js";
import { representativeColor, rgbToHsl } from "../app/js/color.js";

const lyric = {is_synced:true,offset_ms:250,user_delay_ms:1000,
  lines:[{time_ms:1000,text:"你，好 👨‍👩‍👧‍👦!"},{time_ms:4000,text:"Next"}]};

test("weighted fallback preserves graphemes and total duration, giving punctuation less time",()=>{
  const timing = lineTiming(lyric,0,5000);
  assert.equal(timing.level,"simulated");
  assert.equal(timing.words.map(w=>w.text).join(""),lyric.lines[0].text);
  const [han,punctuation]=timing.words;
  assert(han.duration_ms>punctuation.duration_ms);
  assert(timing.words.some(w=>w.text==="👨‍👩‍👧‍👦"));
  const last=timing.words.at(-1);
  assert(Math.abs(last.time_ms+last.duration_ms-4000)<.001);
  assert.equal(wordProgress(han,han.time_ms-1),0);
  assert.equal(wordProgress(han,han.time_ms+han.duration_ms),1);
  assert.equal(wordProgress(han,han.time_ms+han.duration_ms/2),.5);
});
test("native word data takes priority; corrupt, partial, and backwards records fall back",()=>{
  const base={is_synced:true,lines:[{time_ms:100,text:"你好"},{time_ms:1500,text:"End"}],
    word_lines:[{time_ms:100,words:[{text:"你",time_ms:100,duration_ms:400},{text:"好",time_ms:700,duration_ms:800}]}]};
  assert.equal(lineTiming(base,0,5000).level,"native");
  for(const change of [w=>w[1].text="错",w=>w[1].time_ms=200,w=>w[0].duration_ms=0,w=>w[0].time_ms=NaN]) {
    const bad=structuredClone(base);change(bad.word_lines[0].words);
    assert.equal(lineTiming(bad,0,5000).level,"simulated");
  }
  assert.equal(lineTiming(base,0,5000,"line").level,"line");
  assert.equal(lineTiming({...base,is_synced:false},0,5000).level,"line");
});
test("positive user delay means later and lyric click reverses exactly the same clock",()=>{
  assert.equal(lyricPosition(lyric,1750),1000);
  assert.equal(lyricSeek(lyric,1000),1750);
  for (const delay of [-30000,-500,0,1000,30000]) {
    const adjusted={...lyric,user_delay_ms:delay};
    assert.equal(lyricPosition(adjusted,lyricSeek(adjusted,40000)),40000);
  }
  assert.equal(lyricSeek({...lyric,user_delay_ms:-30000},1000),0);
  assert.equal(lyricSeek(lyric,1000,100),100);
  assert.equal(lyricPosition({offset_ms:-100},1000),900);
});
test("last lines stop simulating across instrumental tails and blank or ended lines use fallback",()=>{
  const single={is_synced:true,lines:[{time_ms:1000,text:"尾声"}]};
  const words=lineTiming(single,0,200000).words;
  assert.equal(words.at(-1).time_ms+words.at(-1).duration_ms,13000);
  assert.equal(lineTiming(single,0,500).level,"line");
  assert.equal(lineTiming({...single,lines:[{time_ms:0,text:" "}]},0,3000).level,"line");
});
test("ratings favor actual metadata matches and judge content only after retrieval",()=>{
  const track={title:"夜曲",artist:"周杰伦",duration_ms:200000};
  assert.equal(candidateRating(track,{...track,title:"夜 曲"}).score,100);
  assert(candidateRating(track,track).score>candidateRating(track,{title:"Nocturne",artist:"Unknown",duration_ms:100000}).score);
  assert.equal(qualityRating({lines:[]}).stars,0);
  assert.equal(qualityRating({is_synced:false,lines:[{text:"Text"}]}).stars,2);
  assert.equal(qualityRating(lyric).stars,4);
  assert.equal(qualityRating({...lyric,translations:[{text:"Hello"}]}).stars,5);
});
test("cover sampling respects dominant white and black area rather than bright accents",()=>{
  for (const neutral of [0,248]) {
    const pixels=[...Array.from({length:80},()=>[neutral,neutral,neutral,255]).flat(),...Array.from({length:20},()=>[255,0,80,255]).flat()];
    const c=representativeColor(pixels);
    assert(Math.abs(c.r-neutral)<1 && Math.abs(c.g-neutral)<1 && Math.abs(c.b-neutral)<1);
  }
  for (const [r,g,b] of [[230,40,30],[25,170,60],[25,70,220],[190,40,190],[230,170,20]]) {
    const c=representativeColor(Array.from({length:100},(_,i)=>[r-i%5,g,b,255]).flat());
    assert(Math.abs(rgbToHsl(c).h-rgbToHsl({r,g,b}).h)<.02);
  }
});
