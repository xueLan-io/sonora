import { $,el,fmtTime } from "./ui.js";
import { icon,setIcon } from "./icons.js";
import { bindVolumePopover } from "./volume-popover.js";
import { seekFromPointer,bufferedSegments,videoShortcut } from "./video-math.js";

export function createVideoControls(callbacks){
  const button=(id,label,image,action)=>el("button",{id,class:"icon-btn","aria-label":label,title:label,onclick:action},icon(image));
  const canvas=el("canvas",{id:"video-canvas",width:1280,height:720,"aria-label":"视频画面",role:"img"});
  const hover=el("output",{id:"video-seek-preview",class:"video-seek-preview",hidden:true});
  const buffer=el("div",{class:"video-seek-buffer","aria-hidden":true});
  const fill=el("div",{class:"video-seek-fill","aria-hidden":true});
  const thumb=el("div",{class:"video-seek-thumb","aria-hidden":true});
  const seek=el("div",{id:"video-seek",class:"video-seek",role:"slider",tabindex:0,"aria-label":"视频进度","aria-valuemin":0,"aria-valuemax":0,"aria-valuenow":0},buffer,fill,thumb,hover);
  const volume=el("input",{id:"video-volume",type:"range",min:0,max:1,step:.01,value:.8,"aria-label":"视频音量"});
  const volumeText=el("output",{id:"video-volume-percent"},"80%");
  const muteToggle=el("button",{class:"volume-mute-toggle"},"静音");
  const volumeWrap=el("div",{class:"volume-control"},button("video-mute","调整视频音量（右键静音）","volume-2",()=>{}),el("div",{class:"volume-popover",role:"group","aria-label":"视频音量控制"},volume,volumeText,muteToggle));
  $("#video-mute",volumeWrap).classList.add("volume-trigger");
  const current=()=>callbacks.current()?.element;
  bindVolumePopover(volumeWrap,()=>{const transport=current();if(transport)transport.muted=!transport.muted;});
  volume.addEventListener("input",()=>{if(current())current().volume=Number(volume.value);});
  const speed=el("select",{id:"video-speed","aria-label":"视频播放速度"},...[.5,.75,1,1.25,1.5,2,3,4].map(v=>el("option",{value:v},`${v}×`)));
  speed.addEventListener("change",()=>{if(current())current().playbackRate=Number(speed.value);});
  const audio=el("select",{id:"video-audio-track","aria-label":"音轨"});
  audio.addEventListener("change",()=>current()?.command("audio",Number(audio.value)).catch(()=>{}));
  const subtitle=el("select",{id:"video-subtitle-track","aria-label":"字幕轨道"});
  subtitle.addEventListener("change",()=>current()?.command("subtitle",Number(subtitle.value)).catch(()=>{}));
  const subVisible=el("input",{type:"checkbox",id:"video-subtitles-enabled","aria-label":"显示视频字幕"});
  const size=el("input",{id:"video-subtitle-size",type:"range",min:16,max:72,step:1,"aria-label":"字幕大小"});
  const color=el("input",{id:"video-subtitle-color",type:"color","aria-label":"字幕颜色"});
  subVisible.addEventListener("change",()=>callbacks.preference({subtitles:subVisible.checked}));
  size.addEventListener("input",()=>{size.title=`${size.value}px`;callbacks.preference({subtitle_size:Number(size.value)});});
  color.addEventListener("input",()=>callbacks.preference({subtitle_color:color.value}));
  const field=(text,input)=>el("label",{class:"video-setting"},el("span",{},text),input);
  const subtitles=el("div",{id:"video-subtitle-panel",class:"video-menu",popover:"auto"},el("h3",{},"字幕"),field("显示字幕",subVisible),field("字幕轨道",subtitle),el("button",{class:"btn",id:"video-load-subtitle",onclick:()=>callbacks.pickSubtitle(false)},"加载 SRT / ASS…"),el("button",{class:"btn",id:"video-associate-subtitle",onclick:()=>callbacks.pickSubtitle(true)},"为歌曲与此 MV 关联字幕…"),field("字幕大小",size),field("字幕颜色",color),el("p",{class:"muted small"},"MV 优先内嵌字幕；无内嵌时读取关联外挂。"));
  const fit=el("select",{id:"video-fit","aria-label":"视频画面比例"},el("option",{value:"contain"},"适应 · 完整画面"),el("option",{value:"cover"},"铺满 · 等比裁切"),el("option",{value:"fill"},"拉伸 · 填满画面"));
  fit.addEventListener("change",()=>callbacks.preference({fit:fit.value}));
  const display=el("div",{id:"video-display-panel",class:"video-menu",popover:"auto"},el("h3",{},"画面"),field("画面比例",fit),
    el("button",{class:"btn",id:"video-rotate",onclick:()=>current()?.command("rotate",((current()?.state.rotation||0)+90)%360).catch(()=>{})},icon("rotate-cw"),"旋转 90°"),
    el("button",{class:"btn",id:"video-set-cover",title:"暂停在想要的画面后，把当前帧设为 MV 封面",onclick:()=>callbacks.setCover?.()},icon("image-plus"),"用当前帧做封面"),
    el("button",{class:"btn",id:"video-reset-cover",onclick:()=>callbacks.resetCover?.()},icon("rotate-cw"),"恢复自动封面"),
    el("p",{class:"muted small"},"暂停到想要的画面，再点「用当前帧做封面」。"));
  const subtitleButton=button("video-subtitle-button","字幕设置","captions",()=>{});subtitleButton.setAttribute("popovertarget",subtitles.id);
  const displayButton=button("video-display-button","画面设置","sliders-horizontal",()=>{});displayButton.setAttribute("popovertarget",display.id);
  const transport=el("div",{class:"video-transport"},button("video-toggle","播放视频","play",callbacks.toggle),el("span",{id:"video-time",class:"video-time"},"0:00 / 0:00"),el("span",{class:"video-control-spacer"}),volumeWrap,speed,audio,subtitleButton,displayButton,button("video-detach","独立小窗（单独置顶）","external-link",callbacks.detach),button("video-mini","应用内小窗","picture-in-picture-2",callbacks.mini),button("video-fullscreen","视频全屏","maximize",callbacks.fullscreen));
  const tools=el("div",{class:"video-controls"},seek,transport);
  const title=el("span",{id:"video-title"});
  const head=el("div",{class:"video-overlay-head"},title,el("span",{class:"video-control-spacer"}),button("video-pin","图钉：小窗置顶","locate-fixed",callbacks.pin),button("video-to-audio","切回对应歌曲","music",callbacks.toAudio),button("video-restore","返回视频页面","maximize",callbacks.restore),button("video-close","关闭视频并返回音乐","x",callbacks.close));
  const status=el("p",{id:"video-status",class:"video-status",role:"status"});
  const stage=el("div",{id:"video-stage",class:"video-stage",tabindex:0,"aria-label":"视频播放器"},canvas,head,status,tools,subtitles,display);
  function placeMenus(){
    for(const [panel,trigger] of [[subtitles,subtitleButton],[display,displayButton]]){
      if(!panel.matches(":popover-open"))continue;
      const anchor=trigger.getBoundingClientRect(),box=panel.getBoundingClientRect();
      panel.style.left=`${Math.max(12,Math.min(anchor.right-box.width,innerWidth-box.width-12))}px`;
      panel.style.top=`${Math.max(12,Math.min(anchor.top-box.height-10,innerHeight-box.height-12))}px`;
    }
  }
  for(const panel of [subtitles,display])panel.addEventListener("toggle",placeMenus);
  window.addEventListener("resize",placeMenus);document.addEventListener("fullscreenchange",placeMenus);
  const hint=el("div",{id:"video-osd",class:"video-osd",hidden:true,"aria-live":"polite"});stage.append(hint);
  let osdTimer,hideTimer,drag=null,preview=null,frame=0,lastTracks="",bufferKey="";
  function osd(text){hint.textContent=text;hint.hidden=false;clearTimeout(osdTimer);osdTimer=setTimeout(()=>hint.hidden=true,1200);}
  function reveal(){stage.classList.add("controls-visible");clearTimeout(hideTimer);hideTimer=setTimeout(()=>{if(!current()?.paused&&!stage.querySelector(".video-controls :focus-visible,.video-overlay-head :focus-visible,:popover-open,.volume-open"))stage.classList.remove("controls-visible");},2300);}
  stage.addEventListener("pointermove",reveal);stage.addEventListener("focusin",reveal);
  canvas.addEventListener("dblclick",event=>{event.preventDefault();callbacks.fullscreen();});
  let clickTimer;
  canvas.addEventListener("click",()=>{clearTimeout(clickTimer);clickTimer=setTimeout(()=>{callbacks.toggle();stage.focus({preventScroll:true});},220);});
  canvas.addEventListener("dblclick",()=>clearTimeout(clickTimer));
  function previewAt(x){const value=seekFromPointer(x,seek.getBoundingClientRect(),current()?.duration);hover.textContent=fmtTime(value*1000);hover.style.left=`${Math.max(0,Math.min(100,(x-seek.getBoundingClientRect().left)/Math.max(1,seek.clientWidth)*100))}%`;hover.hidden=false;return value;}
  seek.addEventListener("pointermove",event=>{const value=previewAt(event.clientX);if(drag!==null){preview=value;paint();}});
  seek.addEventListener("pointerleave",()=>{if(drag===null)hover.hidden=true;});
  seek.addEventListener("pointerdown",event=>{if(event.button!==0||!current()?.duration)return;event.preventDefault();drag=event.pointerId;preview=previewAt(event.clientX);seek.setPointerCapture(drag);paint();});
  seek.addEventListener("pointerup",event=>{if(event.pointerId!==drag)return;const target=previewAt(event.clientX);drag=null;preview=null;hover.hidden=true;seek.releasePointerCapture(event.pointerId);if(current())current().currentTime=target;});
  seek.addEventListener("pointercancel",()=>{drag=null;preview=null;hover.hidden=true;paint();});
  seek.addEventListener("keydown",event=>{const t=current();if(!t)return;let value=null;if(event.key==="ArrowLeft")value=t.currentTime-5;if(event.key==="ArrowRight")value=t.currentTime+5;if(event.key==="Home")value=0;if(event.key==="End")value=t.duration;if(value!==null){event.preventDefault();event.stopPropagation();t.currentTime=value;}});
  function keyboard(event){
    if(stage.querySelector(":popover-open"))return;
    const action=videoShortcut(event);if(!action)return;event.preventDefault();event.stopPropagation();
    const t=current();if(!t)return;
    if(action[0]==="toggle")callbacks.toggle();
    if(action[0]==="seek"){t.currentTime=t.currentTime+action[1];osd(`${action[1]>0?"快进":"后退"} 5 秒`);}
    if(action[0]==="volume"){t.volume=t.volume+action[1];osd(`音量 ${Math.round(t.volume*100)}%`);}
  }
  stage.addEventListener("keydown",keyboard);
  // Route video shortcuts while focus is on the page background, without stealing list navigation.
  document.addEventListener("keydown",event=>{if(callbacks.current()&&callbacks.isMain()&&!stage.contains(event.target)&&!event.target.closest("button,input,textarea,select,[role=slider],tr,[contenteditable=true]")&&!document.querySelector(":popover-open")&&$("#modal-mask").hidden){keyboard(event);}},true);
  document.addEventListener("pointerdown",event=>{if(!event.target.closest(".volume-control")){volumeWrap.classList.remove("volume-open");$("#video-mute",volumeWrap).setAttribute("aria-expanded","false");}});
  new ResizeObserver(()=>{
    // 画面在独立小窗里时，surface 尺寸由小窗自己上报，主窗不要再抢着设。
    if(callbacks.detached?.())return;
    const rect=stage.getBoundingClientRect();if(rect.width>0&&rect.height>0&&current())current().command("surface",{width:Math.round(Math.min(1920,rect.width*devicePixelRatio)),height:Math.round(Math.min(1080,rect.height*devicePixelRatio))}).catch(()=>{});
  }).observe(stage);
  function paint(){
    const model=callbacks.current(),t=model?.element;if(!t)return;
    const s=t.state,p=callbacks.preferences(),position=preview??t.currentTime,percent=s.duration>0?position/s.duration*100:0;
    fill.style.width=`${percent}%`;thumb.style.left=`${percent}%`;
    seek.setAttribute("aria-valuemax",String(s.duration));seek.setAttribute("aria-valuenow",String(position));seek.setAttribute("aria-valuetext",`${fmtTime(position*1000)} / ${fmtTime(s.duration*1000)}`);
    $("#video-time",stage).textContent=`${fmtTime(position*1000)} / ${fmtTime(s.duration*1000)}`;
    setIcon($("#video-toggle",stage),t.paused?"play":"pause");$("#video-toggle",stage).setAttribute("aria-label",t.paused?"播放视频":"暂停视频");
    stage.classList.toggle("video-paused",t.paused);stage.classList.toggle("video-loading",!s.ready||s.seeking);
    title.textContent=`${s.title} · ${s.indexed?"入库 MV":"临时播放"}`;
    status.textContent=s.error||(!s.ready?"正在打开视频…":s.seeking?"正在定位…":"");
    $("#video-to-audio",stage).hidden=!s.bound_id;
    $("#video-associate-subtitle",stage).hidden=!s.indexed||!s.bound_id;
    if(document.activeElement!==volume)volume.value=s.volume;volume.style.setProperty("--volume-fill",`${s.volume*100}%`);volumeText.textContent=`${Math.round(s.volume*100)}%`;muteToggle.textContent=s.muted?"取消静音":"静音";setIcon($("#video-mute",stage),s.muted?"volume-x":"volume-2");
    if(document.activeElement!==speed)speed.value=String(s.speed||1);
    if(document.activeElement!==size)size.value=p.subtitle_size;subVisible.checked=p.subtitles;if(document.activeElement!==color)color.value=p.subtitle_color;fit.value=p.fit;
    const tracks=JSON.stringify(s.tracks);
    if(tracks!==lastTracks){lastTracks=tracks;
      audio.replaceChildren(...s.tracks.filter(t=>t.kind==="audio").map((t,i)=>el("option",{value:t.id,selected:t.selected},`${t.title||`音轨 ${i+1}`} ${t.language?`· ${t.language}`:""}`)));
      subtitle.replaceChildren(el("option",{value:0},"关闭此字幕轨"),...s.tracks.filter(t=>t.kind==="sub").map((t,i)=>el("option",{value:t.id,selected:t.selected},`${t.title||`字幕 ${i+1}`} ${t.language?`· ${t.language}`:""}${t.external?" · 外挂":" · 内嵌"}`)));
      audio.hidden=s.tracks.filter(t=>t.kind==="audio").length<2;
      audio.value=String(s.tracks.find(t=>t.kind==="audio"&&t.selected)?.id||0);subtitle.value=String(s.tracks.find(t=>t.kind==="sub"&&t.selected)?.id||0);
    }
    const nextBuffer=JSON.stringify([s.buffered,s.duration]);
    if(nextBuffer!==bufferKey){bufferKey=nextBuffer;buffer.replaceChildren(...bufferedSegments(s.buffered,s.duration).map(segment=>el("i",{style:`left:${segment.left}%;width:${segment.width}%`})))}
  }
  function animate(){paint();frame=requestAnimationFrame(animate);}
  return {stage,canvas,paint,osd,reveal,start(){cancelAnimationFrame(frame);frame=requestAnimationFrame(animate);reveal();},stop(){cancelAnimationFrame(frame);clearTimeout(hideTimer);clearTimeout(clickTimer);clearTimeout(osdTimer);lastTracks="";},fullscreen(active){setIcon($("#video-fullscreen",stage),active?"minimize":"maximize");$("#video-fullscreen",stage).setAttribute("aria-label",active?"退出视频全屏":"视频全屏");}};
}
