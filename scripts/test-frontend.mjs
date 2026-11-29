import { test } from "node:test";
import assert from "node:assert/strict";
import { matches, sortTracks, visibleTracks } from "../app/js/library-data.js";
const tracks = [
  {id:"a",title:"Song 10",artist:"Aimer",album:"Album",genre:"Rock",disc_no:1,track_no:2,date_added:10},
  {id:"b",title:"Song 2",artist:"Aimer",album:"Album",genre:"Pop",disc_no:1,track_no:1,date_added:20},
  {id:"c",title:"夜曲",artist:"周杰伦",album:"十一月",genre:"Pop",date_added:30},
];
test("search supports multiple words across title and artist without changing category",()=>{
  assert(matches(tracks[0],"aimer 10"));assert(!matches(tracks[0],"Aimer 2"));assert(matches(tracks[2],"周杰 夜"));
});
test("album ordering follows disc and track metadata while names sort naturally",()=>{
  assert.deepEqual(sortTracks(tracks.slice(0,2),"album").map(t=>t.id),["b","a"]);
  assert.deepEqual(sortTracks(tracks.slice(0,2),"title").map(t=>t.id),["b","a"]);
});
test("favorite and recent collections preserve independent semantics",()=>{
  const stats=new Map([["a",{favorite:true,last_played:10}],["b",{favorite:false,last_played:20}]]);
  assert.deepEqual(visibleTracks(tracks,stats,"favorites","","title").map(t=>t.id),["a"]);
  assert.deepEqual(visibleTracks(tracks,stats,"recent","","title").map(t=>t.id),["b","a"]);
});

test("default is newest added first and does not mutate the source list",()=>{
  assert.deepEqual(sortTracks(tracks).map(t=>t.id),["c","b","a"]);
  assert.deepEqual(tracks.map(t=>t.id),["a","b","c"]);
});

test("recent defaults to last played but respects an explicit sorting choice",()=>{
  const stats=new Map([["a",{last_played:30}],["b",{last_played:10}]]);
  assert.deepEqual(visibleTracks(tracks,stats,"recent","").map(t=>t.id),["a","b"]);
  assert.deepEqual(visibleTracks(tracks,stats,"recent","","title").map(t=>t.id),["b","a"]);
});

test("favorites default to latest added and still honor search",()=>{
  const stats=new Map(tracks.map(t=>[t.id,{favorite:true}]));
  assert.deepEqual(visibleTracks(tracks,stats,"favorites","").map(t=>t.id),["c","b","a"]);
  assert.deepEqual(visibleTracks(tracks,stats,"favorites","Aimer").map(t=>t.id),["b","a"]);
});

test("duration is numeric ascending and play count is numeric descending with missing stats",()=>{
  const sample=[{id:"a",title:"A",duration_ms:10000},{id:"b",title:"B",duration_ms:2000},{id:"c",title:"C",duration_ms:3000}];
  const stats=new Map([["a",{play_count:2}],["b",{play_count:10}]]);
  assert.deepEqual(sortTracks(sample,"duration_ms").map(t=>t.id),["b","c","a"]);
  assert.deepEqual(sortTracks(sample,"play_count",{stats}).map(t=>t.id),["b","a","c"]);
});

test("rating sorts descending with play count as tiebreak and unrated last",()=>{
  const sample=[{id:"a",title:"A"},{id:"b",title:"B"},{id:"c",title:"C"},{id:"d",title:"D"}];
  const stats=new Map([["a",{rating:5,play_count:1}],["b",{rating:5,play_count:9}],["c",{rating:4,play_count:99}],["d",{play_count:50}]]);
  assert.deepEqual(sortTracks(sample,"rating",{stats}).map(t=>t.id),["b","a","c","d"]);
});
test("ten thousand tracks keep complete search results without mutating source order",()=>{
  const large=Array.from({length:10000},(_,i)=>({...tracks[0],id:String(i),title:`Track ${i}`}));
  const result=visibleTracks(large,new Map(),"all","Track 9999","title");
  assert.equal(result.length,1);assert.equal(result[0].id,"9999");assert.equal(large[0].id,"0");
});
