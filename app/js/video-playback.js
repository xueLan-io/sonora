import { api,call,invoke } from "./api.js";
import { $,el,toast,closeModal } from "./ui.js";
import { store } from "./store.js";
import { navigate } from "./main.js";
import { updateSettings } from "./settings-state.js";
import { createVideoControls } from "./video-controls.js";
import { createVideoSurface } from "./video-surface.js";
import { nativeWindow } from "./window-chrome.js";
import { VideoTransport } from "./video-transport.js";
import { takeShared, sharedElement } from "./motion.js";

let queue=[],sequence=0,owner=null,resumeAudio=null,controls,surface,miniHost,miniPinned=false;
let lifecycle=Promise.resolve(),prefTimer,prefPatch={},pollTimer,historyTimer;
// 独立小窗（video-window.html）交接：detached 为真时主窗不画画面，
// 只有小窗报 ready 才停自己的渲染循环，只有小窗真的关掉才把画面接回来。
let detached=false,detachReady=null,detachTimer=0,detachNote=null,detaching=false;
const changed=()=>document.dispatchEvent(new CustomEvent("video-state-changed"));
const run=task=>{const result=lifecycle.catch(()=>{}).then(task);lifecycle=result;return result;};
const error=reason=>toast(reason?.message||String(reason),"error");
const defaults={volume:.8,muted:false,speed:1,subtitles:true,subtitle_size:36,subtitle_color:"#ffffff",fit:"contain"};
export function videoPreferences(){return {...defaults,...store.settings?.video};}
export function setVideoQueue(videos){queue=videos.filter(video=>video.available);paintAudioSwitch();}

/** 用播放器当前帧覆盖 MV 封面；所有读 video_thumbnail 的界面自动跟上。 */
export async function setVideoCover(){
  const current=store.videoPlayback;if(!current)return;
  if(detached)throw Error("视频正在独立小窗播放，请先收回小窗再取当前帧");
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
    fullscreen:toggleVideoFullscreen,detach:()=>detachVideo().catch(error),detached:()=>detached,close:()=>stopVideo(true).then(()=>navigate("mv")).catch(error),toAudio:()=>switchVideoToAudio().catch(error),pickSubtitle:associate=>pickVideoSubtitle(associate).catch(error),
    setCover:()=>setVideoCover().catch(error),resetCover:()=>resetVideoCover().catch(error)});
  $("#video-host").append(controls.stage);surface=createVideoSurface(controls.canvas);
  $("#video-back").onclick=()=>navigate("mv");
  document.addEventListener("view-changed",()=>{if(store.videoPlayback)setVideoMini(store.activeView!=="video");});
  document.addEventListener("stop-video",event=>{const promise=stopVideo(false);event.detail?.waits?.push(promise);});
  document.addEventListener("fullscreenchange",()=>{controls.fullscreen(document.fullscreenElement===controls.stage);});
  document.addEventListener("settings-restored",()=>{const video=store.videoPlayback;if(video)video.element.command("preferences",videoPreferences()).catch(()=>{});});
  window.__TAURI__.event.listen("video-snapshot",event=>{const current=store.videoPlayback;if(current)current.element.accept(event.payload);});
  window.__TAURI__.event.listen("video-window-ready",()=>{detachReady?.(true);});
  window.__TAURI__.event.listen("video-window-closed",restoreDetached);
  // 关到托盘再回来时可能错过 closed 事件：窗口一拿回焦点就核对一次小窗是否还在。
  window.addEventListener("focus",verifyDetached);
  document.addEventListener("visibilitychange",()=>{if(!document.hidden)verifyDetached();});
  async function poll(){try{if(store.videoPlayback){const s=await api.videoSnapshot();store.videoPlayback?.element.accept(s);}}catch{}finally{pollTimer=setTimeout(poll,document.hidden?1000:500);}}poll();
  window.addEventListener("pagehide",()=>{clearTimeout(pollTimer);clearTimeout(prefTimer);surface.dispose();controls.stop();if(detached)invoke("close_video_window").catch(()=>{});if(Object.keys(prefPatch).length)api.patchSettings({video:videoPreferences()}).catch(()=>{});});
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
      // MV 卡片 → 视频页：封面飞进画面中央。快照 320ms 过期，openVideo 往返慢时直接跳过，
      // 不拿陈旧矩形乱飞；目标不在视口内（滚出/隐藏）也由 sharedElement 自行放弃。
      requestAnimationFrame(()=>{
        if(store.activeView!=="video"||!controls.stage.getClientRects().length)return;
        const from=takeShared({kind:"video"});
        if(from)sharedElement(from,controls.stage,{duration:240,radius:"12px"});
      });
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
    if(detached){detached=false;clearDetachNote();invoke("close_video_window").catch(()=>{});}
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
  if(detached){toast("视频正在独立小窗播放，请先收回小窗");return;}
  try{if(document.fullscreenElement===controls.stage)await document.exitFullscreen();else{document.dispatchEvent(new CustomEvent("close-listening"));await controls.stage.requestFullscreen();}}
  catch(reason){error(reason);}
}
// ---- 独立小窗（video-window.html）----
/** 把画面交给独立置顶小窗：窗口是 setup 预创建的，这里只 show 并等小窗回 ready。
 *  没等到就收窗回退，绝不让视频"两边都不显示"。 */
async function detachVideo(){
  const current=store.videoPlayback;
  // detaching：双击按钮会并发两次交接，后者覆盖 detachReady，前者超时后又把小窗关掉。
  if(!current||detached||detaching)return;
  detaching=true;
  const ready=new Promise(resolve=>{detachReady=resolve;detachTimer=setTimeout(()=>resolve(false),4000);});
  let ok=false;
  try{
    await invoke("open_video_window");
    ok=await ready;
  }catch(reason){clearTimeout(detachTimer);detachReady=null;detaching=false;throw reason;}
  clearTimeout(detachTimer);detachReady=null;detaching=false;
  if(!ok){await invoke("close_video_window").catch(()=>{});throw Error("独立小窗没有就绪，画面仍留在主窗");}
  if(store.videoPlayback!==current){await invoke("close_video_window").catch(()=>{});return;}
  detached=true;
  surface.stop();controls.stop();
  // 把隐藏的 stage 放回页面宿主并清掉应用内小窗的内联定位：
  // 否则空的 #video-mini-host 仍是一个固定尺寸盒子，会挡住底下的点击。
  $("#video-host").append(controls.stage);
  miniHost.style.left="";miniHost.style.top="";miniHost.style.right="";miniHost.style.bottom="";
  controls.stage.hidden=true;
  if(miniPinned){try{await nativeWindow()?.setAlwaysOnTop?.(false);}catch{}}
  showDetachNote();
}
/** 小窗关掉后把画面接回主窗：会话没变，不用重新 open 视频。 */
function restoreDetached(){
  if(!detached)return;
  detached=false;clearDetachNote();
  const current=store.videoPlayback;if(!current)return;
  if(store.activeView==="video")$("#video-host").append(controls.stage);
  else miniHost.append(controls.stage);
  controls.stage.hidden=false;
  surface.start(current.element.state.session);
  controls.start();controls.reveal();
  // 小窗把 surface 尺寸改成了自己的；接回来要按主窗当前尺寸重报一次。
  const rect=controls.stage.getBoundingClientRect();
  if(rect.width>0&&rect.height>0)current.element.command("surface",{width:Math.round(Math.min(1920,rect.width*devicePixelRatio)),height:Math.round(Math.min(1080,rect.height*devicePixelRatio))}).catch(()=>{});
  if(store.activeView!=="video")applyMiniPin();
  changed();
}
async function verifyDetached(){
  if(!detached)return;
  try{const open=await invoke("video_window_open");if(!open)restoreDetached();}catch{}
}
function showDetachNote(){
  clearDetachNote();
  detachNote=el("div",{class:"video-detached-note"},
    el("p",{},"视频正在独立小窗里播放（单独置顶）。"),
    el("button",{class:"btn",type:"button",onclick:()=>invoke("return_video_window").catch(error)},"收回小窗"));
  $("#video-host").append(detachNote);
}
function clearDetachNote(){detachNote?.remove();detachNote=null;}

/** 应用内小窗：同一个播放 surface 在页面内换宿主，换页不断播。
 *  真正的"拖出主窗、单独置顶"走独立小窗（上面的 detachVideo）。 */
export function setVideoMini(mini){
  if(!store.videoPlayback||detached)return;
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
