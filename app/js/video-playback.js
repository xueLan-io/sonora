import { api,call,invoke } from "./api.js";
import { $,el,toast,closeModal } from "./ui.js";
import { store } from "./store.js";
import { navigate } from "./main.js";
import { updateSettings } from "./settings-state.js";
import { createVideoControls } from "./video-controls.js";
import { createVideoSurface } from "./video-surface.js";
import { nativeWindow } from "./window-chrome.js";
import { VideoTransport } from "./video-transport.js";

let queue=[],sequence=0,owner=null,resumeAudio=null,controls,surface,miniHost,miniPinned=false;
let lifecycle=Promise.resolve(),prefTimer,prefPatch={},pollTimer,historyTimer;
const changed=()=>document.dispatchEvent(new CustomEvent("video-state-changed"));
const run=task=>{const result=lifecycle.catch(()=>{}).then(task);lifecycle=result;return result;};
const error=reason=>toast(reason?.message||String(reason),"error");
const defaults={volume:.8,muted:false,speed:1,subtitles:true,subtitle_size:36,subtitle_color:"#ffffff",fit:"contain"};
export function videoPreferences(){return {...defaults,...store.settings?.video};}
export function setVideoQueue(videos){queue=videos.filter(video=>video.available);paintAudioSwitch();}

/** 用播放器当前帧覆盖 MV 封面；所有读 video_thumbnail 的界面自动跟上。 */
export async function setVideoCover(){
  const current=store.videoPlayback;if(!current)return;
  const data=controls.canvas.toDataURL("image/png").split(",")[1];
  if(!data)throw new Error("当前没有可保存的画面");
  const cover=await call(api.setVideoThumbnail,[current.path,data]);
  current.cover=cover||null;changed();notifyCoverChanged();toast("已把当前帧设为 MV 封面");
}
export async function resetVideoCover(){
  const current=store.videoPlayback;if(!current)return;
  await call(api.resetVideoThumbnail,[current.path]);
  let cover=null;try{cover=await api.videoThumbnail(current.path);}catch{}
  current.cover=cover;changed();notifyCoverChanged();toast("已恢复自动封面");
}
function notifyCoverChanged(){
  document.dispatchEvent(new CustomEvent("video-cover-changed"));
  document.dispatchEvent(new CustomEvent("video-history-changed"));
}

export function setVideoPreference(patch){
  store.settings.video={...videoPreferences(),...patch};Object.assign(prefPatch,patch);clearTimeout(prefTimer);
  prefTimer=setTimeout(()=>{
    const video=videoPreferences();prefPatch={};updateSettings({video}).catch(()=>{});
    store.videoPlayback?.element.command("preferences",video).catch(()=>{});
  },120);
}

export function initVideoPlayback(){
  try{miniPinned=localStorage.getItem("sonora.miniPinned")==="1";}catch{}
  miniHost=el("div",{id:"video-mini-host","aria-label":"应用内视频小窗"});document.body.append(miniHost);
  controls=createVideoControls({current:()=>store.videoPlayback,preferences:videoPreferences,preference:setVideoPreference,
    isMain:()=>store.activeView==="video",toggle:()=>videoAction("toggle"),mini:()=>navigate("mv"),restore:()=>navigate("video"),pin:()=>toggleMiniPin(),
    fullscreen:toggleVideoFullscreen,close:()=>stopVideo(true).then(()=>navigate("mv")).catch(error),toAudio:()=>switchVideoToAudio().catch(error),pickSubtitle:associate=>pickVideoSubtitle(associate).catch(error),
    setCover:()=>setVideoCover().catch(error),resetCover:()=>resetVideoCover().catch(error)});
  $("#video-host").append(controls.stage);surface=createVideoSurface(controls.canvas);
  $("#video-back").onclick=()=>navigate("mv");
  document.addEventListener("view-changed",()=>{if(store.videoPlayback)setVideoMini(store.activeView!=="video");});
  document.addEventListener("stop-video",event=>{const promise=stopVideo(false);event.detail?.waits?.push(promise);});
  document.addEventListener("fullscreenchange",()=>{controls.fullscreen(document.fullscreenElement===controls.stage);});
  document.addEventListener("settings-restored",()=>{const video=store.videoPlayback;if(video)video.element.command("preferences",videoPreferences()).catch(()=>{});});
  window.__TAURI__.event.listen("video-snapshot",event=>{const current=store.videoPlayback;if(current)current.element.accept(event.payload);});
  async function poll(){try{if(store.videoPlayback){const s=await api.videoSnapshot();store.videoPlayback?.element.accept(s);}}catch{}finally{pollTimer=setTimeout(poll,document.hidden?1000:500);}}poll();
  window.addEventListener("pagehide",()=>{clearTimeout(pollTimer);clearTimeout(prefTimer);surface.dispose();controls.stop();if(Object.keys(prefPatch).length)api.patchSettings({video:videoPreferences()}).catch(()=>{});});
  initMiniDrag();
  document.addEventListener("video-state-changed",paintAudioSwitch);
  document.addEventListener("playback-state",paintAudioSwitch);
  $("#audio-to-video").onclick=()=>switchAudioToVideo().catch(error);
  api.getVideos().then(setVideoQueue).catch(()=>{});
}

function paintAudioSwitch(){const track=(store.audioPlayer||store.player)?.track;const button=$("#audio-to-video");if(button)button.hidden=!!store.videoPlayback||!queue.some(v=>v.track_ids.includes(track?.id));}
export async function switchAudioToVideo(){
  const audio=store.audioPlayer||store.player;if(!audio?.track)return;
  const videos=await api.getVideos();setVideoQueue(videos);
  const video=queue.find(v=>v.track_ids.includes(audio.track.id));if(!video){toast("这首歌曲还没有可用 MV");return;}
  return playVideo(video.path,video.title,audio.track.id,{syncFromAudio:true});
}

export function playVideo(path,title,boundId=null,options={}){
  const request=++sequence;
  return run(async()=>{
    if(request!==sequence)return;
    const audio=store.audioPlayer||store.player;
    const context=resumeAudio||{id:audio?.track?.id,position:audio?.position_ms||0,playing:!!audio?.playing,queue:audio?.queue||[]};
    const sync=options.syncFromAudio&&audio?.track?.id===boundId;
    await stopCurrent(false);if(request!==sequence){resumeAudio=context;return;}
    resumeAudio=context;
    const lease=`MV:${Date.now()}:${request}`;
    try{
      await call(api.playbackAction,["owner-on",[],lease]);owner=lease;
      if(request!==sequence){await stopCurrent(false);resumeAudio=context;return;}
      document.dispatchEvent(new CustomEvent("close-listening"));closeModal();
      const snapshot=await call(api.openVideo,[{path,title,bound_id:boundId,start_ms:sync?audio.position_ms:null,paused:sync?!audio.playing:false,generation:Date.now()*1000+request}]);
      if(request!==sequence){await api.controlVideo({session:snapshot.session,action:"stop",value:null});await stopCurrent(false);resumeAudio=context;return;}
      const transport=new VideoTransport(snapshot,s=>{
        if(store.videoPlayback?.element!==transport)return;
        changed();controls.paint();
        if(s.ended&&!transport.endedHandled){transport.endedHandled=true;if(s.indexed)videoAction("next");}
        if(!s.ended)transport.endedHandled=false;
      },setVideoPreference,error,api.controlVideo);
      store.videoPlayback={element:transport,path,title,boundId:snapshot.bound_id,id:snapshot.id,indexed:snapshot.indexed,cover:null};
      controls.stage.hidden=false;navigate("video");surface.start(snapshot.session);controls.start();changed();
      const rect=controls.stage.getBoundingClientRect();transport.command("surface",{width:Math.round(rect.width*devicePixelRatio),height:Math.round(rect.height*devicePixelRatio)}).catch(()=>{});
      api.videoThumbnail(path).then(cover=>{if(request===sequence&&store.videoPlayback){store.videoPlayback.cover=cover;changed();}}).catch(()=>{});
      clearTimeout(historyTimer);historyTimer=setTimeout(()=>document.dispatchEvent(new CustomEvent("video-history-changed")),2500);
    }catch(reason){await stopCurrent(false);if(request===sequence&&context.playing)await invoke("resume").catch(()=>{});throw reason;}
  });
}

async function stopCurrent(resume){
  const current=store.videoPlayback,context=resumeAudio;
  let failure;
  if(current){
    try{await api.controlVideo({session:current.element.state.session,action:"stop",value:null});}catch(reason){failure=reason;}
    current.element.dispose();store.videoPlayback=null;surface.stop();controls.stop();
    if(miniPinned)toggleMiniPin();
    if(document.fullscreenElement===controls.stage)await document.exitFullscreen().catch(()=>{});
    $("#video-host").append(controls.stage);controls.stage.hidden=true;
    document.dispatchEvent(new CustomEvent("video-history-changed"));
  }
  const lease=owner;owner=null;
  if(lease)try{await call(api.playbackAction,["owner-off",[],lease]);}catch(reason){failure??=reason;}
  resumeAudio=null;changed();
  if(resume&&context?.playing&&(store.audioPlayer?.track?.id===context.id))await invoke("resume");
  if(failure)throw failure;
}
export function stopVideo(resume=false){++sequence;return run(()=>stopCurrent(resume));}

export async function switchVideoToAudio(){
  const current=store.videoPlayback;if(!current?.boundId)return;
  const id=current.boundId,position=Math.round(current.element.currentTime*1000),playing=!current.element.paused;
  await stopVideo(false);
  const audio=store.audioPlayer;
  const duration=store.trackMap.get(id)?.duration_ms||0;
  const target=duration?Math.min(position,Math.max(0,duration-20)):position;
  if(audio?.track?.id===id){await api.seek(target);if(playing)await api.resume();else await api.pause();}
  else {const ids=audio?.queue?.includes(id)?audio.queue:[id];await api.playTracks(ids,ids.indexOf(id),target);if(!playing)await api.pause();}
  navigate("library");
}

export async function pickVideoSubtitle(associate=false){const path=await call(api.pickSubtitle);if(path)return loadVideoSubtitle(path,associate);}
export async function loadVideoSubtitle(path,associate=false){
  const current=store.videoPlayback;if(!current){toast("请先打开视频，再加载字幕");return;}
  if(associate){if(!current.boundId||!current.indexed)throw Error("请先绑定入库 MV 与歌曲");await call(api.bindVideoSubtitle,[current.id,current.boundId,path]);}
  if(associate&&current.element.state.tracks.some(t=>t.kind==="sub"&&!t.external)){toast("已关联外挂字幕；当前优先使用内嵌字幕");return;}
  await current.element.command("subtitle-file",path);setVideoPreference({subtitles:true});toast(associate?"已关联此歌曲与 MV 的外挂字幕":"已加载视频字幕");
}

async function toggleVideoFullscreen(){
  try{if(document.fullscreenElement===controls.stage)await document.exitFullscreen();else{document.dispatchEvent(new CustomEvent("close-listening"));await controls.stage.requestFullscreen();}}
  catch(reason){error(reason);}
}
/** 小窗优先用独立 Tauri 窗口；只有收到小窗的 ready 事件才隐藏主窗画面，
 *  否则一律退回应用内小窗，绝不让视频"两边都不显示"。 */
export function setVideoMini(mini){
  if(!store.videoPlayback)return;
  if(document.fullscreenElement===controls.stage){document.exitFullscreen().then(()=>setVideoMini(mini)).catch(error);return;}
  controls.stage.hidden=false;(mini?miniHost:$("#video-host")).append(controls.stage);controls.reveal();
  if(mini)applyMiniPin();
  else{
    miniHost.style.left="";miniHost.style.top="";miniHost.style.right="";miniHost.style.bottom="";
    if(miniPinned)toggleMiniPin();
  }
}
/** 小窗图钉：把主窗置顶，从而让应用内小窗浮在所有窗口之上。
 *  单窗口架构下的近似实现（连同主窗一起置顶），可随时在小窗里关掉。 */
async function applyMiniPin(){
  try{await nativeWindow()?.setAlwaysOnTop?.(miniPinned);}catch{}
  const button=$("#video-pin");
  if(button){button.setAttribute("aria-pressed",String(miniPinned));button.title=miniPinned?"取消置顶":"图钉：小窗置顶";}
}
export async function toggleMiniPin(){
  miniPinned=!miniPinned;
  try{localStorage.setItem("sonora.miniPinned",miniPinned?"1":"0");}catch{}
  await applyMiniPin();
}
function initMiniDrag(){
  let drag;
  controls.stage.querySelector(".video-overlay-head").addEventListener("pointerdown",event=>{
    if(!miniHost.contains(controls.stage)||event.target.closest("button")||event.button!==0)return;
    const box=miniHost.getBoundingClientRect();drag={id:event.pointerId,x:event.clientX-box.left,y:event.clientY-box.top};event.currentTarget.setPointerCapture(event.pointerId);event.preventDefault();
  });
  controls.stage.querySelector(".video-overlay-head").addEventListener("pointermove",event=>{if(drag?.id!==event.pointerId)return;const box=miniHost.getBoundingClientRect();miniHost.style.left=`${Math.max(12,Math.min(innerWidth-box.width-12,event.clientX-drag.x))}px`;miniHost.style.top=`${Math.max(40,Math.min(innerHeight-box.height-105,event.clientY-drag.y))}px`;miniHost.style.right="auto";miniHost.style.bottom="auto";});
  for(const name of ["pointerup","pointercancel"])controls.stage.querySelector(".video-overlay-head").addEventListener(name,()=>drag=null);
  window.addEventListener("resize",()=>{if(!miniHost.contains(controls.stage))return;const box=miniHost.getBoundingClientRect();if(box.right>innerWidth||box.bottom>innerHeight){miniHost.style.left="";miniHost.style.top="";miniHost.style.right="22px";miniHost.style.bottom="112px";}});
}

export function videoAction(action){
  const current=store.videoPlayback;if(!current)return false;const video=current.element;
  if(action==="toggle"){(video.paused?video.play():video.pause()).catch(()=>{});}
  else if(action==="pause")video.pause().catch(()=>{});
  else if(action==="next"||action==="prev"){
    if(!current.indexed)return false;
    const index=queue.findIndex(v=>v.id===current.id),next=index>=0?queue[index+(action==="next"?1:-1)]:null;if(!next)return false;
    playVideo(next.path,next.title,next.track_ids[0]).catch(error);
  }else return false;
  return true;
}
export function videoPlayerState(audio){
  const current=store.videoPlayback;if(!current)return audio;
  const video=current.element,bound=store.trackMap.get(current.boundId);
  return {...audio,track:{id:current.id,title:current.title,artist:bound?.artist||"视频",album:bound?.album||"",path:current.path,format:"VIDEO",cover_path:current.cover||bound?.cover_path,supported:true},
    playing:!video.paused&&!video.ended,position_ms:Math.round(video.currentTime*1000)||0,duration_ms:Math.round(video.duration*1000)||0,volume:video.volume,muted:video.muted,speed:video.playbackRate,notice:video.state.error};
}
