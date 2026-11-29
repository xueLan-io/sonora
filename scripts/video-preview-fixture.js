// Browser-only fixture; native decoding is covered by the separate libmpv probe.
let videoState=null,videoRevision=0;
const videoRecords=new Map(query.has('mvCount')?videos.filter((v,i)=>i%2===0).map((v,i)=>[v.id,{id:v.id,position_ms:32000+i*12000,duration_ms:220000,completed:i%4===3,last_played:Date.now()-i*1000}]):[]);
function videoResult(){return videoState?clone({...videoState,revision:++videoRevision}):{session:""};}
function saveVideoFixture(){if(videoState)videoRecords.set(videoState.id,{id:videoState.id,position_ms:videoState.position*1000,duration_ms:videoState.duration*1000,completed:false,last_played:videoState.indexed?Date.now():0});}
function videoInvoke(cmd,args){
  if(cmd==="video_history")return [...videoRecords.values()].filter(row=>row.last_played);
  if(cmd==="video_snapshot")return videoResult();
  if(cmd==="pick_subtitle")return "C:/fixture/external.ass";
  if(cmd==="pick_video_files")return ["C:/fixture/video.webm"];
  if(cmd==="index_video_files")return {scanned:1,indexed:1,errors:[]};
  if(cmd==="bind_video_subtitle")return null;
  if(cmd==="open_video"){
    saveVideoFixture();const input=args.open;const entry=videos.find(v=>v.path===input.path);
    const id=entry?.id||"video:temporary";
    videoState={session:"fixture-video",id,path:input.path,title:input.title,indexed:!!entry,bound_id:input.bound_id,ready:true,paused:input.paused,ended:false,seeking:false,position:(input.start_ms??videoRecords.get(id)?.position_ms??0)/1000,duration:180,volume:settings.video?.volume??.8,muted:settings.video?.muted??false,speed:settings.video?.speed??1,rotation:0,error:null,buffered:[[0,120]],tracks:[{id:1,kind:"audio",title:"国语",language:"zho",codec:"aac",selected:true},{id:2,kind:"audio",title:"English",language:"eng",codec:"aac",selected:false},{id:1,kind:"sub",title:"内嵌 ASS",language:"eng",selected:true,external:false}]};
    emit("video-snapshot",videoResult());return videoResult();
  }
  if(cmd==="control_video"){
    const c=args.control;if(!videoState||videoState.session!==c.session)throw "视频会话已变更";
    switch(c.action){
      case "pause":videoState.paused=c.value;break;
      case "seek":videoState.position=Math.max(0,Math.min(videoState.duration,c.value));break;
      case "volume":videoState.volume=c.value;break;
      case "muted":videoState.muted=c.value;break;
      case "speed":videoState.speed=c.value;break;
      case "rotate":videoState.rotation=c.value;break;
      case "preferences":Object.assign(videoState,{volume:c.value.volume,muted:c.value.muted,speed:c.value.speed});break;
      case "audio":case "subtitle":videoState.tracks.forEach(t=>{if(t.kind===(c.action==="audio"?"audio":"sub"))t.selected=t.id===c.value;});break;
      case "subtitle-file":videoState.tracks.filter(t=>t.kind==="sub").forEach(t=>t.selected=false);videoState.tracks.push({id:2,kind:"sub",title:"外挂 ASS",selected:true,external:true});break;
      case "stop":saveVideoFixture();videoState=null;return {session:""};
    }
    saveVideoFixture();emit("video-snapshot",videoResult());return videoResult();
  }
  return undefined;
}
setInterval(()=>{if(videoState){if(!videoState.paused)videoState.position=Math.min(videoState.duration,videoState.position+.12*videoState.speed);emit("video-snapshot",videoResult());}},120);
