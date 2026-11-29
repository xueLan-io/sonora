import { clampTime } from "./video-math.js";

// Media-element-shaped adapter also drives the existing global transport controls.
export class VideoTransport {
  constructor(snapshot,onChange,onPreference,onError,send){this.state=snapshot;this.at=performance.now();this.onChange=onChange;this.onPreference=onPreference;this.onError=onError;this.send=send;this.pendingSeek=null;this.writes=new Map();this.pending=new Map();this.disposed=false;}
  accept(snapshot){
    if(this.disposed||snapshot.session!==this.state.session||(snapshot.revision||0)<=(this.state.revision||0))return;
    if(this.pendingSeek!==null&&((!snapshot.seeking&&Math.abs(snapshot.position-this.pendingSeek)<.4)||performance.now()-this.seekAt>3000))this.pendingSeek=null;
    this.state={...snapshot};for(const [key,value] of this.pending)this.state[key]=value;
    this.at=performance.now();this.onChange(this.state);
  }
  async command(action,value){
    const owner=this.state.session;
    if(this.disposed)return;
    try{const snapshot=await this.send({session:owner,action,value});this.accept(snapshot);return snapshot;}
    catch(error){this.onError(error);throw error;}
  }
  get currentTime(){return this.pendingSeek??clampTime(this.state.position+(!this.paused&&!this.ended?(performance.now()-this.at)/1000*this.playbackRate:0),this.duration);}
  set currentTime(value){
    const target=clampTime(value,this.duration);this.pendingSeek=target;this.seekAt=performance.now();this.onChange(this.state);
    this.command("seek",target).catch(()=>{if(this.pendingSeek===target)this.pendingSeek=null;});
  }
  get duration(){return this.state.duration||0;}
  get paused(){return this.state.paused;}
  get ended(){return this.state.ended;}
  get volume(){return this.state.volume;}
  set volume(value){const volume=Math.max(0,Math.min(1,Number(value)||0));this.state.volume=volume;if(volume>0)this.muted=false;this.schedule("volume",volume);this.onPreference({volume});this.onChange(this.state);}
  get muted(){return this.state.muted;}
  set muted(value){this.state.muted=!!value;this.schedule("muted",!!value);this.onPreference({muted:!!value});this.onChange(this.state);}
  get playbackRate(){return this.state.speed||1;}
  set playbackRate(value){const speed=Math.max(.25,Math.min(4,Number(value)||1));this.state.speed=speed;this.schedule("speed",speed);this.onPreference({speed});this.onChange(this.state);}
  schedule(action,value){
    this.pending.set(action,value);clearTimeout(this.writes.get(action));
    this.writes.set(action,setTimeout(async()=>{
      this.writes.delete(action);
      try{const snapshot=await this.command(action,value);if(this.pending.get(action)===value){this.pending.delete(action);if(snapshot?.session===this.state.session&&snapshot.revision>=this.state.revision){this.state={...snapshot};for(const [key,next] of this.pending)this.state[key]=next;this.onChange(this.state);}}}
      catch{if(this.pending.get(action)===value)this.pending.delete(action);}
    },50));
  }
  async play(){if(this.ended)await this.command("seek",0);return this.command("pause",false);}
  pause(){return this.command("pause",true);}
  dispose(){this.disposed=true;this.writes.forEach(timer=>clearTimeout(timer));this.writes.clear();this.pending.clear();}
}
