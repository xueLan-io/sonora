// Isolated UI fixture server. Never imports, edits or writes the user's music database.
import { createServer } from "node:http";
import { readFileSync } from "node:fs";
import { resolve, extname, sep } from "node:path";
import { fileURLToPath } from "node:url";
const root = fileURLToPath(new URL("../app/", import.meta.url));
const fixture = String.raw`
(() => {
  const query=new URL(location.href).searchParams, visual=query.has('visual');
  const size=Number(new URL(location.href).searchParams.get('size'))||48;
  const failPatch=new URL(location.href).searchParams.get('failPatch');
  const lyricCase=new URL(location.href).searchParams.get('lyricCase');
  const failDelay=new URL(location.href).searchParams.has('failDelay');
  const playlistSize=Number(new URL(location.href).searchParams.get('playlistSize'))||3;
  const uxDelay=Number(query.get('uxDelay'))||0, uxFail=query.get('uxFail');
  let tracks=Array.from({length:size},(_,i)=>({id:'t'+i,path:'C:/fixture/'+i+'.flac',title:i===0?'永远是深夜有多好 · 长歌词测试':i===1?'第二首 · 快速切歌验证':'歌曲 '+String(i).padStart(5,'0'),artist:'艺术家 '+i%7,album:'专辑 '+i%10,album_artist:'艺术家 '+i%7,genre:i%2?'Pop':'Rock',year:2020+i%6,track_no:Math.floor(i/10)+1,disc_no:1,duration_ms:280000,sample_rate:44100,channels:2,bit_depth:16,format:i%2?'MP3':'FLAC',cover_path:i%3===0?'fixture-cover':null,supported:true,date_added:1700000000+i}));
  if(visual)tracks.forEach((t,i)=>Object.assign(t,{title:['潮汐来信','日落之前','没有封面的歌'][i%3]+(i>3?' '+String(i).padStart(2,'0'):''),artist:'Sonora Ensemble',album:['TIDELINES / 海岸','AMBER / 暮色','夜間の想い','仕事の聴き','HARBOR LIGHTS / 灯塔','MIDNIGHT ECHO / 夜声'][i%6],cover_path:query.get('cover')==='none'?null:query.get('cover')==='broken'?'broken-cover':query.has('covers')?['coast-cover','amber-cover','reference-cover'][i%3]:i%3===0?'coast-cover':i%3===1?'amber-cover':null,path:i>=44?'D:/Backup/SONORA/已归档/无损合集 / 很 长 的 目 录 名 字 用 来 测 试 省 略 显 示/'+i+'.flac':t.path}));
  if(query.has('artistNames')){const names=query.get('artistNames').split(',');tracks.forEach((t,i)=>t.artist=names[i%names.length]);}
  if(query.has('reference'))tracks.forEach(t=>Object.assign(t,{title:'お勉強しといてよ (得好好学习喔)',artist:'ずっと真夜中でいいのに。',cover_path:'reference-cover'}));
  if(query.has('unsupported'))tracks[0].supported=false;
  const stats={}, playlists=[{id:'p1',name:'夜间听歌',track_ids:['t0','t1','t2'],is_smart:false,created:1},{id:'p2',name:'工作时听',track_ids:['t3','t4'],is_smart:false,created:2}];
  playlists[0].track_ids=tracks.slice(0,playlistSize).map(t=>t.id);
  // EQ 曲线夹具：玩家曲线（含一条设备曲线）+ 内置目录；规则同后端 eq_profiles.rs
  const fixtureEqProfiles=[
    {id:'user:u:fixture-vocal',name:'夜间人声',scope:'universal',source:'user',gains:[-1,0,1,2,3,3,2,1,0,-1],match_names:[],note:''},
    {id:'user:d:fixture-speaker',name:'书架音箱',scope:'device',source:'user',gains:[2,1,0,0,-1,0,1,2,2,1],device_kind:'speaker',match_names:['speaker','音箱'],note:''},
    {id:'user:d:fixture-airpods',name:'AirPods Pro',scope:'device',source:'user',gains:[3,4,2,-1,0,1,2,3,2,1],device_kind:'earbuds',match_names:['airpods'],note:''}
  ];
  let settings={background_image:null,window_opacity:1,fullscreen_mode:'large',reduce_motion:false,lyric_mode:'original',word_mode:'auto',desktop_lyrics:{enabled:false,locked:false,click_through:false,x:null,y:null},theme:'dark',accent:'#6d5df6',dynamic_color:true,music_folders:[],volume:.5,muted:false,mode:'sequential',eq:[2,1,0,0,-1,0,1,2,2,1],eq_enabled:true,eq_profiles:fixtureEqProfiles,active_eq:'user:d:fixture-speaker',eq_auto_match:true,crossfade_ms:0,gapless:true,speed:1,viz_enabled:true,output_device:null};
  if(visual)Object.assign(settings,{onboarding_done:true,fullscreen_mode:query.get('scene')||'letter',theme:query.get('theme')||'dark',lyric_mode:query.has('bilingual')?'bilingual':'original',reduce_motion:query.has('reduce'),viz_enabled:!query.has('noViz'),background_image:query.get('theme')==='custom'?'amber-cover':null,
    wallpaper_enabled:true,wallpaper_blur:55,
    wallpapers:[{id:'w-coast',kind:'picture',title:'潮汐 · 静态壁纸',media_path:'coast-cover',source_folder:'C:/fixture/coast',preview_path:'coast-cover'},{id:'w-amber',kind:'scene',title:'暮色 · 场景壁纸',media_path:'C:/fixture/amber.json',source_folder:'C:/fixture/amber',preview_path:'amber-cover'}],
    wallpaper:{id:'w-coast',kind:'picture',title:'潮汐 · 静态壁纸',media_path:'coast-cover',source_folder:'C:/fixture/coast',preview_path:'coast-cover'},
    music_folders:['C:/fixture','D:/Backup/SONORA/已归档/无损合集 / 很 长 的 目 录 名 字 用 来 测 试 省 略 显 示'],pluginDisabled:['Cover Art Bridge']});
  // ?eqDevice=<名字>：模拟指定的输出设备，用来预览“切到这台设备会自动套用哪条曲线”
  let state={track:null,playing:false,position_ms:0,duration_ms:0,queue:[],queue_keys:[],queue_index:0,output_device:query.get('eqDevice')||'Fixture speaker',volume:.5,muted:false,mode:'sequential',speed:1},calls={}, queueSerial=0;
  const syncKeys=()=>{if(state.queue_keys.length!==state.queue.length)state.queue_keys=state.queue.map(()=>String(++queueSerial));};
  const clone=x=>x===undefined?null:structuredClone(x);
  const lyricCache={};
  const metrics=()=>document.documentElement.dataset.fixtureCalls=JSON.stringify(calls);
  const begin=index=>{state.queue_index=index;state.track=tracks.find(t=>t.id===state.queue[index]);state.duration_ms=state.track?.duration_ms||0;state.position_ms=Number(query.get('start'))||0;state.playing=!query.has('paused');if(state.track)stats[state.track.id]={...(stats[state.track.id]||{rating:0,play_count:0,favorite:false}),last_played:Date.now(),play_count:(stats[state.track.id]?.play_count||0)+1};};
  const group=field=>Object.values(tracks.reduce((out,t)=>{(out[t[field]]??={album:field==='album'?t.album:null,artist:t.artist,album_count:1,track_count:0,track_ids:[]}).track_ids.push(t.id);out[t[field]].track_count++;return out;},{}));
  const events=new Map();const emit=(name,payload)=>(events.get(name)||[]).forEach(fn=>fn({payload:clone(payload)}));
  const animate=Element.prototype.animate;
  Element.prototype.animate=function(...args){if(this.classList.contains('favorite-btn'))document.documentElement.dataset.fixtureFavoriteAnimation=JSON.stringify({id:this.id||this.closest('[data-id]')?.dataset.id,at:performance.now()});return animate.apply(this,args);};
  document.addEventListener('contextmenu',event=>{document.documentElement.dataset.fixtureContextPrevented=String(event.defaultPrevented);});
  const videos=Array.from({length:Number(query.get('mvCount'))||1},(_,i)=>({id:'v'+(i+1),path:'C:/fixture/video'+(i||'')+'.webm',title:i?['潮汐来信 · Live at the Coast','日落之前 / Official Music Video','夜行电台 · Acoustic Session','给未来的一封信'][i%4]+' '+String(i+1).padStart(2,'0'):'示例 MV',available:i%11!==10,track_ids:i%3===0?['t'+i%size]:[]}));
  const fixtureTaskStarted=Date.now();
  // F16/F19 实测夹具：模拟可取消扫描与批量收藏的部分失败
  const scanState={cancel:false,progress:{active:false,done:0,total:0,current:'',kind:'import',cancelling:false}};
  const fixtureMetadata=()=>{const active=query.get('metadata')==='active' && Date.now()-fixtureTaskStarted<7000;return {id:query.has('metadata')?'fixture-metadata':'',kind:'lyrics',active,cancelling:false,done:active?2:4,current:active?'正在搜索歌词':'补全完成',warning:null,rows:query.has('metadata')?tracks.slice(0,4).map((t,i)=>({id:t.id,title:t.title,status:active&&i>1?'pending':i===3?'review':'saved',message:i===3?'候选版本需要手动核对':'歌词已保存'})):[]};};
  /* VIDEO_PREVIEW_FIXTURE */
  window.__TAURI__={event:{listen:async(name,fn)=>{events.set(name,[...(events.get(name)||[]),fn]);return ()=>events.set(name,events.get(name).filter(f=>f!==fn));}},core:{convertFileSrc:(path,protocol)=>protocol==='video-frame'?'/video-fixture-frame/'+path:/\.(webm|mp4)$/i.test(path)?'/fixture-video.mp4':path==='broken-cover'?'/missing-cover.svg':'/fixture-cover.svg?palette='+encodeURIComponent(path),invoke:async(cmd,args={})=>{
    calls[cmd]=(calls[cmd]||0)+1;metrics();
    const vr=videoInvoke(cmd,args);if(vr!==undefined)return vr;
    if(uxDelay && ['search_lyrics','download_lyrics','store_lyrics','create_playlist','rename_playlist','edit_playlist','write_tags'].includes(cmd))await new Promise(r=>setTimeout(r,uxDelay));
    if(uxFail===cmd)throw '测试：操作失败，原有资料保留';
    switch(cmd){
      case 'integration_status':return {audio:!!settings.fixtureRegistered,video:!!settings.fixtureRegistered,exe:'D:/Sonora/Sonora.exe',portable:true};
      case 'dlna_discover':return visual?[{id:'r1',name:'客厅电视 · Sony Bravia',location:'192.168.1.23:80'},{id:'r2',name:'书房音箱 · Sonos One',location:'192.168.1.41:1400'}]:[];
      case 'register_player':settings.fixtureRegistered=true;return null;
      case 'unregister_player':settings.fixtureRegistered=false;return null;
      case 'data_package_info':return {
        data_dir:'D:/Sonora/data',
        rows:[
          {name:'decrypted',bytes:1027604480,files:642,excluded:false},
          {name:'scenes',bytes:647000000,files:88,excluded:false},
          {name:'backgrounds',bytes:26214400,files:6,excluded:false},
          {name:'covers',bytes:8388608,files:320,excluded:false},
          {name:'library.redb',bytes:3985408,files:1,excluded:false},
          {name:'lyrics',bytes:3145728,files:210,excluded:false},
          {name:'library.stats.sqlite',bytes:1468006,files:1,excluded:false},
          {name:'video-covers',bytes:1048576,files:4,excluded:false},
          {name:'tidy-reports',bytes:204800,files:3,excluded:false},
          {name:'decrypt-reports',bytes:112640,files:2,excluded:false},
          {name:'metadata-batch-last.json',bytes:4096,files:1,excluded:false},
          {name:'mounts',bytes:0,files:0,excluded:false},
          {name:'webview',bytes:129000000,files:4000,excluded:true},
          {name:'library.stats.sqlite-wal',bytes:983040,files:1,excluded:true}
        ],
        total_bytes:1719176742,
        total_files:1278,
        estimates:{core:44572262,with_scenes:691572262,with_decrypted:1072176742,all:1719176742},
        estimate_seconds:{core:1,with_scenes:11,with_decrypted:17,all:28},
        excluded:['data/webview','data/library.stats.sqlite-wal','data/library.stats.sqlite-shm'],
        last_restore:{ok:true,at:'2026-12-06 22:41:03',before:'D:/Sonora/data.before-restore-20261206-224103',files:1042,bytes:1680000000,relocated:318},
        pending:null
      };
      case 'data_package_progress':return {active:false,kind:'',phase:'done',done:0,total:0,bytes_done:0,bytes_total:0,current:'',cancelling:false,error:null,result:null};
      case 'open_default_apps':case 'clear_video_cache':case 'cancel_video_compat':return null;
      case 'format_capabilities':return {compat:true,audio:['mp3','flac','ape','wma','wv','tta','opus'],video:['mp4','mkv','avi','wmv','flv','ts','rmvb','mxf']};
      case 'local_update_status':return {version:'0.5.0',portable:true,directory:'D:/Sonora',result:null};
      case 'inspect_local_update':if(query.has('badUpdate'))throw '更新文件校验失败：Sonora.exe';return {current:'0.5.0',version:'0.5.1',notes:'界面测试用更新预览；不会安装真实程序。',files:75,bytes:80000000};
      case 'install_local_update':return null;
      case 'get_videos':return clone(videos);
      case 'decrypt_info':return {available:true,output_dir:'D:/音乐/解密输出'};
      case 'get_decrypt_progress':return {id:'',active:false,cancelling:false,rows:[],done:0,total:0,current:'',error:null};
      case 'metadata_batch_progress':return fixtureMetadata();
      case 'search_covers':return {candidates:Array.from({length:6},(_,i)=>({title:args.title,artist:args.artist,album:['TIDELINES / 海岸','AMBER / 暮色'][i%2],duration_ms:280000,provider:i%2?'Apple Music':'网易云',score:98-i*5,reason:'歌名、歌手和时长匹配',url:'/fixture-cover.svg?palette='+['coast-cover','amber-cover'][i%2]})),warnings:[]};
      // 插件管理 / 歌手简介 / 歌词版本（界面预览夹具）
      case 'plugins_info':return {available:true,plugins:[{name:'sonora_plugins',version:'v1 经典包（兼容）',abi:1,capabilities:['lyrics_search','lyrics_fetch','cover_search','cover_fetch'],enabled:!(settings.pluginDisabled||[]).includes('sonora_plugins'),path:'D:/Sonora/plugins/sonora_plugins.dll'},{name:'Cover Art Bridge',version:'2.4.0',abi:2,capabilities:['cover_search','cover_fetch','artist_info'],enabled:!(settings.pluginDisabled||[]).includes('Cover Art Bridge'),path:'D:/Sonora/plugins/Cover Art Bridge.dll'}],failed:visual?[{path:'D:/Sonora/plugins/legacy_probe.dll',error:'ABI v9 高于本程序，已跳过'}]:[],dir:'D:/Sonora/plugins'};
      case 'plugins_toggle':{const off=new Set(settings.pluginDisabled||[]);if(args.enabled)off.delete(args.name);else off.add(args.name);settings.pluginDisabled=[...off];return null;}
      case 'plugins_import':return null;
      case 'plugins_open_dir':return 'D:/Sonora/plugins';
      case 'get_artist_meta':{const bio=(settings.artistBios||{})[args.name];return bio?{bio,source:'手动编辑',updated_at:Date.now()}:null;}
      case 'set_artist_meta':{settings.artistBios=settings.artistBios||{};settings.artistBios[args.name]=args.bio;return {bio:args.bio,source:'手动编辑',updated_at:Date.now()};}
      case 'fetch_artist_info':return {bio:'声屿示例歌手简介：用于预览简介卡的换行、长度与滚动表现。这几行文字用来检查简介卡在较长内容下的展示效果，超过最大高度时会出现内滚动，布局不应被撑破。',source:'在线获取'};
      case 'list_lyrics_versions':return {active_key:null,active_source:'LRCLIB / 123456',versions:[{key:'download:LRCLIB:123456',label:'LRCLIB',saved_at_ms:Date.now()-86400000},{key:'download:网易云歌词:99',label:'网易云歌词',saved_at_ms:Date.now()-3600000}],local_sources:['外挂 .lrc']};
      case 'set_lyrics_choice':return null;
      case 'take_open_files':return [];
      case 'video_thumbnail':return 'fixture-cover';
      case 'set_video_thumbnail':return 'fixture-cover';
      case 'reset_video_thumbnail':return null;
      case 'video_resolution':{const n=Number(String(args.path).match(/video(\d*)/)?.[1]||0);return [[3840,2160],[1920,1080],[2560,1440],[7680,4320],[1280,720]][n%5];}
      case 'video_history':return [
        {id:'v1',position_ms:42000,duration_ms:210000,completed:false,last_played:Math.floor(Date.now()/1000)-120,audio_track:0,subtitle_track:0,external_subtitle:null},
        {id:'v2',position_ms:180000,duration_ms:180000,completed:true,last_played:Math.floor(Date.now()/1000)-90000,audio_track:0,subtitle_track:0,external_subtitle:null},
        {id:'v3',position_ms:9000,duration_ms:90000,completed:false,last_played:Math.floor(Date.now()/1000)-180000,audio_track:0,subtitle_track:0,external_subtitle:null},
        {id:'v4',position_ms:0,duration_ms:120000,completed:false,last_played:Math.floor(Date.now()/1000)-400000,audio_track:0,subtitle_track:0,external_subtitle:null}
      ];
      case 'cover_data_url':return 'data:image/svg+xml;base64,'+btoa('<svg xmlns="http://www.w3.org/2000/svg" width="400" height="400"><rect width="400" height="400" fill="#6a4b8a"/></svg>');
      case 'save_export_file':case 'pick_cover_image':return null;
      case 'set_playlist_track_cover':return {status:'saved',track:{id:args.trackId,title:tracks.find(t=>t.id===args.trackId)?.title||''},sidecar_saved:true,duplicate_track_id:null,duplicate_title:null};
      case 'prepare_video':return args.path;
      case 'bind_mv':videos.forEach(v=>v.track_ids=v.track_ids.filter(id=>id!==args.trackId));if(args.videoId)videos.find(v=>v.id===args.videoId).track_ids.push(args.trackId);return null;
      case 'forget_video':videos.splice(videos.findIndex(v=>v.id===args.id),1);return null;
      case 'get_ranking':return {rows:Object.entries(stats).filter(([,s])=>s.play_count).map(([id,s])=>({id,play_count:s.play_count,updated_at:s.last_played})),history_since:1728000000,since:args.period==='week'?1728000000:null};
      case 'get_missing_tracks':return [{id:'t2',title:'失效歌曲',original_path:'C:/old/失效.flac',status:'missing',reason:'文件已移动'}];
      case 'repair_library':{
        const total=Number(query.get('scanTotal'))||0;
        const perFile=Number(query.get('scanDelay'))||0;
        if(!perFile)return {scanned:48,missing:1,matched:1,failed:0,rows:[{id:'t2',title:'失效歌曲',original_path:'C:/old/失效.flac',new_path:'C:/new/失效.flac',status:'repaired'}],errors:[],cancelled:false};
        const progress=scanState.progress;
        progress.active=true;progress.kind='repair';progress.cancelling=false;progress.total=total;
        let done=0;
        for(let i=1;i<=total;i++){
          if(scanState.cancel){scanState.cancel=false;progress.cancelling=true;break;}
          progress.done=i;progress.current='C:/fixture/候选 '+String(i).padStart(5,'0')+'.flac';
          await new Promise(r=>setTimeout(r,perFile));
          done=i;
        }
        const cancelled=progress.cancelling;
        progress.active=false;progress.cancelling=false;
        if(cancelled)return {scanned:done,missing:0,matched:0,failed:0,rows:[],errors:[],cancelled:true};
        return {scanned:total,missing:1,matched:1,failed:0,rows:[{id:'t2',title:'失效歌曲',original_path:'C:/old/失效.flac',new_path:'C:/new/失效.flac',status:'repaired'}],errors:[],cancelled:false};
      }
      case 'path_status':return {exists:true,path:args.path};
      case 'get_sound_diagnostics':return {actual_output:'Fixture speaker',configured_output:null,windows_mono:false,enhancements:'请人工核对设备增强',stereo_policy:'超过双声道拒绝',audition:'Foobar2000 对照试听'};
      case 'appearance_status':return {background_available:true};
      case 'set_desktop_lyrics':settings.desktop_lyrics={...settings.desktop_lyrics,...args.patch};emit('settings-updated',{patch:{desktop_lyrics:settings.desktop_lyrics},settings});return clone(settings.desktop_lyrics);
      case 'edit_playlist':{const p=playlists.find(p=>p.id===args.id);Object.assign(p,{name:args.name,description:args.description,tags:args.tags});return clone(p);}
      case 'get_settings':if(query.has('settingsFail'))throw '测试：设置读取失败';return clone(settings);
      case 'patch_settings':if(failPatch && Object.hasOwn(args.patch,failPatch))throw '测试：设置写入失败';settings={...settings,...args.patch};emit('settings-updated',{patch:args.patch,settings});return clone(settings);
      case 'get_tracks':return clone(tracks);
      case 'get_albums':return group('album');
      case 'get_artists':return group('artist');
      case 'get_all_stats':return clone(stats);
      case 'get_stats':return clone(stats[args.id]||{rating:0,favorite:false,last_played:0});
      case 'set_favorite':stats[args.id]={...stats[args.id],favorite:args.favorite};return clone(stats[args.id]);
      case 'set_favorites_batch':{
        const failN=Number(query.get('batchFail'))||0;
        const succeeded=[],failed=[];
        (args.ids||[]).forEach((id,i)=>{
          if(i<failN){failed.push({id,error:'测试：单项写入失败'});return;}
          stats[id]={...stats[id],favorite:args.favorite};
          succeeded.push({id,stats:clone(stats[id])});
        });
        return {succeeded,failed};
      }
      case 'cancel_scan':scanState.cancel=true;if(scanState.progress.active)scanState.progress.cancelling=true;return null;
      case 'pick_folder':return query.has('scanTotal')||query.has('scanDelay')?'C:/fixture/待导入':null;
      case 'pick_files':return query.has('scanTotal')||query.has('scanDelay')?['C:/fixture/待导入/歌曲 00001.flac']:null;
      case 'classify_paths':return (args.paths||[]).map(p=>[p,!/\.[a-z0-9]+$/i.test(p)]);
      case 'scan_folder':case 'scan_files':{
        const total=Number(query.get('scanTotal'))||10;
        const perFile=Number(query.get('scanDelay'))||0;
        const progress=scanState.progress;
        progress.active=true;progress.kind='import';progress.cancelling=false;progress.total=total;
        let added=0;
        for(let i=1;i<=total;i++){
          if(scanState.cancel){scanState.cancel=false;progress.cancelling=true;break;}
          progress.done=i;progress.current='C:/fixture/歌曲 '+String(i).padStart(5,'0')+'.flac';
          if(perFile)await new Promise(r=>setTimeout(r,perFile));
          added++;
        }
        const cancelled=progress.cancelling;
        progress.active=false;progress.cancelling=false;
        return {added,updated:0,relocated:0,merged:0,failed:0,errors:[],cancelled};
      }
      case 'set_rating':stats[args.id]={...stats[args.id],rating:args.rating};return clone(stats[args.id]);
      case 'get_playlists':return clone(playlists);
      case 'create_playlist':{const p={id:'p'+Date.now(),name:args.name,track_ids:[],is_smart:false};playlists.push(p);return clone(p);}
      case 'create_smart_playlist':{const p={id:'smart'+Date.now(),name:args.name,rule:args.rule,track_ids:['t1','t2'],is_smart:true};playlists.push(p);return clone(p);}
      case 'refresh_smart_playlist':return null;
      case 'add_to_playlist':{const p=playlists.find(p=>p.id===args.id);p.track_ids=[...new Set([...p.track_ids,...args.trackIds])];return clone(p);}
      case 'remove_from_playlist':{const p=playlists.find(p=>p.id===args.id);p.track_ids=p.track_ids.filter(id=>!args.trackIds.includes(id));return clone(p);}
      case 'rename_playlist':{const p=playlists.find(p=>p.id===args.id);p.name=args.name;return clone(p);}
      case 'reorder_playlist':{const p=playlists.find(p=>p.id===args.id);p.track_ids.splice(args.to,0,p.track_ids.splice(args.from,1)[0]);return clone(p);}
      case 'get_player_state':{
        syncKeys();
        // stateHang=N：前 N 次读取永不返回（模拟挂起丢失的 IPC 回复），用于
        // 复现"等待连接恢复"横幅的出现与自愈。之后的读取正常结算。
        if(query.has('stateHang') && calls['get_player_state']<=Number(query.get('stateHang')))return new Promise(()=>{});
        return clone(state);
      }
      case 'play_tracks':state.queue=args.ids;state.queue_keys=state.queue.map(()=>String(++queueSerial));begin(args.index);return null;
      case 'playback_action':{
        syncKeys();const keys=new Set(args.keys),at=state.queue_keys.indexOf(args.keys[0]);
        if(args.action==='jump'&&at>=0)begin(at);
        if(args.action==='remove'||args.action==='clear'){
          const current=state.queue_keys[state.queue_index], keep=state.queue_keys.map((k,i)=>args.action==='clear'?i<=state.queue_index:!keys.has(k)||k===current);
          state.queue=state.queue.filter((_,i)=>keep[i]);state.queue_keys=state.queue_keys.filter((_,i)=>keep[i]);state.queue_index=state.queue_keys.indexOf(current);
        }
        return clone(state);
      }
      case 'toggle':if(state.track)state.playing=!state.playing;else if(state.queue.length)begin(0);return null;
      case 'pause':state.playing=false;return null;
      case 'resume':if(state.track)state.playing=true;return null;
      case 'remove_tracks':{const ids=new Set(args.ids),before=tracks.length;tracks=tracks.filter(t=>!ids.has(t.id));for(const id of ids)delete stats[id];for(const p of playlists)p.track_ids=p.track_ids.filter(id=>!ids.has(id));return before-tracks.length;}
      case 'clear_playlist':playlists.find(p=>p.id===args.id).track_ids=[];return null;
      case 'delete_playlist':playlists.splice(playlists.findIndex(p=>p.id===args.id),1);return null;
      case 'next':if(state.queue.length)begin((state.queue_index+1)%state.queue.length);return null;
      case 'prev':if(state.queue.length)begin(Math.max(0,state.queue_index-1));return null;
      case 'seek':{
        const track=state.track?.id;
        if(query.has('seekLag'))await new Promise(r=>setTimeout(r,Number(query.get('seekLag'))||1800));
        if(query.has('failSeek'))throw '测试：跳转失败';
        if(state.track?.id===track)state.position_ms=args.ms;return null;
      }
      case 'enqueue':state.queue.push(...args.ids);return null;
      case 'play_next':state.queue.splice(state.queue.length?state.queue_index+1:0,0,...args.ids);return null;
      case 'queue_jump':begin(args.index);return null;
      case 'queue_remove':state.queue.splice(args.index,1);if(args.index<state.queue_index)state.queue_index--;return null;
      case 'queue_clear_upcoming':state.queue=state.track?[state.track.id]:[];state.queue_index=0;return null;
      case 'set_volume':state.volume=args.volume;return null;
      case 'set_muted':state.muted=args.muted;return null;
      case 'set_mode':state.mode=args.mode;return null;
      case 'get_spectrum':return Array.from({length:64},(_,i)=>Math.abs(Math.sin(Date.now()/1000+i/8))*.7);
      case 'get_lyrics':{
        if(query.has('reference'))return {is_synced:true,offset_ms:0,user_delay_ms:0,lines:[{time_ms:69000,text:'こんな理由で'},{time_ms:75000,text:'ファンキーな直感で'},{time_ms:77000,text:'今日の歌だって'},{time_ms:79000,text:'そんな理由で'},{time_ms:81000,text:'飛び込んでみたいけど'},{time_ms:83000,text:'ただ泣きたくて 謀っといて'},{time_ms:85000,text:'集めちゃった感情参考書です'},{time_ms:90000,text:'お勉強しといてよ 解いといてよ'},{time_ms:105000,text:'(今日どうしよう？) も'},{time_ms:109000,text:'前向きに'},{time_ms:113000,text:'(何時までだっけ？) すら'},{time_ms:117000,text:'聞き返せない 危ないから'}],word_lines:[],translations:['因为这个理由','凭着放克的直觉','今天的歌也会改变','因为这样的理由','我就能奋不顾身投入进去','但哭泣的冲动 编织的计谋','集合起来才成就了这本感情参考书','请你来好好学习 仔细作答吧','收到(今天怎么过？)的询问','连积极地回问一句','(你是指到几点为止？)','甚至都不能问 因为太危险了'].map((text,i)=>({time_ms:[69000,75000,77000,79000,81000,83000,85000,90000,105000,109000,113000,117000][i],text}))};
        await new Promise(r=>setTimeout(r,args.id==='t0'?180:25));
        if(lyricCase==='empty' && !lyricCache[args.id])return null;
        if(visual && !lyricCache[args.id]){
          const phrases=lyricCase==='reference'?['ファンキーな直感で','今日の歌だって変わってゆくなら','そんな理由で','飛び込んでみたいけど','ただ泣きたくて、謀っといて','你听，潮汐正经过长夜']:['风从海的那边来','把未寄出的信慢慢展开','你听，潮汐正经过长夜','灯火落在回家的路上','Into the quiet, we find our way','让一首歌找到它的海岸'];
          const interval=lyricCase==='fast'?800:6000;
          const lines=Array.from({length:48},(_,i)=>({time_ms:lyricCase==='delayed'?i*interval+12000:i*interval,text:lyricCase==='long'&&i<2?'这一句很长，需要保留完整的文字与译文，让每一个字都有安放的位置。'.repeat(5):phrases[i%phrases.length]}));
          return {is_synced:lyricCase!=='plain',offset_ms:0,user_delay_ms:0,lines,word_lines:[],translations:lines.map(l=>({time_ms:l.time_ms,text:lyricCase==='long'?'The song carries every word home, even on the longest journey. '.repeat(3):'A letter carried home by the evening tide.'}))};
        }
        return clone(lyricCache[args.id] || {
          is_synced:args.id!=='t2',offset_ms:0,user_delay_ms:0,
          word_lines:lyricCase==='native'?[{time_ms:0,words:[{time_ms:0,duration_ms:900,text:'原生'},{time_ms:1200,duration_ms:800,text:'逐字'}]}]:[],
          translations:Array.from({length:130},(_,i)=>({time_ms:i*2000,text:'在安静中听见回声 · 译文第 '+(i+1)+' 句'})),
          lines:Array.from({length:130},(_,i)=>({time_ms:i*2000,text:lyricCase==='native'&&i===0?'原生逐字':(args.id==='t1'?'第二首歌词':'Into the quiet, we listen')+' · '+(i+1)+(i===50?'，这一句很长，需要换行，不能截断它的文字。'.repeat(6):'')}))});}
      case 'plugins_available':return true;
      case 'plugins_info':return {available:true,name:'sonora_plugins',abi:1,path:'C:/fixture/plugins/sonora_plugins.dll'};
      case 'search_lyrics':return {candidates:Array.from({length:Number(query.get('lyricsSize'))||1},(_,i)=>({provider:'LRCLIB',id:i+1,title:args.title,artist:args.artist,album:'歌词下载测试 '+(i+1),duration_ms:280000})),warnings:[]};
      case 'download_lyrics':{const lyricLines=Number(query.get('lyricLines'))||2;return {is_synced:true,offset_ms:0,source:'UI fixture',lines:Array.from({length:lyricLines},(_,i)=>({time_ms:i*2000,text:i%2?'A song finds its shore':'Into the quiet'})),translations:Array.from({length:lyricLines},(_,i)=>({time_ms:i*2000,text:i%2?'让一首歌找到它的岸':'走进宁静'}))};}
      case 'store_lyrics':lyricCache[args.id]=clone(args.lyric);emit('lyrics-changed',args.id);return {cache_path:'fixture.json',portable_path:'fixture.sidecar.json',warning:null};
      case 'set_lyrics_delay':{
        if(failDelay)throw '测试：延迟写入失败';
        const lyric=lyricCache[args.id] || await window.__TAURI__.core.invoke('get_lyrics',{id:args.id});
        if(!lyric)throw '没有歌词';
        lyricCache[args.id]={...lyric,user_delay_ms:args.delayMs};emit('lyrics-changed',args.id);return clone(lyricCache[args.id]);}
      case 'export_lyrics':return 'fixture.lrc';
      case 'get_tags':return {...tracks.find(t=>t.id===args.id),lyrics:''};
      case 'write_tags':{Object.assign(tracks.find(t=>t.id===args.id),args.edit);return clone(tracks.find(t=>t.id===args.id));}
      case 'get_scan_progress':return clone(scanState.progress.active?scanState.progress:{active:false});
      case 'get_loudness_status':return {total:tracks.length,tagged:0,measured:Math.min(2,tracks.length),missing:Math.max(0,tracks.length-2)};
      case 'scan_loudness':return {measured:0,tagged:0,cached:tracks.length,failed:0,cancelled:false,errors:[]};
      case 'get_native_drop':return {active:false,paths:[]};
      case 'list_audio_devices':return ['Fixture speaker'];
      case 'current_output_device':return 'Fixture speaker';
      case 'engine_info':return {version:'UI fixture',out_sample_rate:48000,supported_formats:['FLAC','MP3']};
      case 'eq_frequencies':return [31.25,62.5,125,250,500,1000,2000,4000,8000,16000];
      case 'eq_catalog':return {universal:[{id:'builtin:u:flat',name:'平直',scope:'universal',source:'builtin',gains:Array(10).fill(0),match_names:[],note:''},{id:'builtin:u:pop',name:'流行',scope:'universal',source:'builtin',gains:[2,3,1,-2,-1,3,2,4,2,1],match_names:[],note:''},{id:'builtin:u:rock',name:'摇滚',scope:'universal',source:'builtin',gains:[4,5,2,-3,-2,2.5,4,5,3,2],match_names:[],note:''},{id:'builtin:u:jazz',name:'爵士',scope:'universal',source:'builtin',gains:[2,3,1,-1,0,2,1,-1,3,2],match_names:[],note:''},{id:'builtin:u:classical',name:'古典',scope:'universal',source:'builtin',gains:[3,2,0,-2,-1,0,1,2,4,3],match_names:[],note:''},{id:'builtin:u:vocal',name:'人声',scope:'universal',source:'builtin',gains:[-2,-1,0,2,4,4,3,1,0,-1],match_names:[],note:''},{id:'builtin:u:bass-boost',name:'低音增强',scope:'universal',source:'builtin',gains:[2,5.5,5,-2.5,-1,0,0,0,0,0],match_names:[],note:''},{id:'builtin:u:treble-boost',name:'高音增强',scope:'universal',source:'builtin',gains:[0,0,0,-.5,-.5,0,1,2,4.5,5],match_names:[],note:''},{id:'builtin:u:headphones',name:'耳机',scope:'universal',source:'builtin',gains:[3,2,0,-2,-1,1,2,3,2,1],match_names:[],note:''}],device:[
        {id:'builtin:d:realme-buds-t310',name:'realme Buds T310',scope:'device',source:'builtin',gains:[-1,-3,-4,-2,.5,1.5,2,1.5,0,1.5],device_kind:'earbuds',match_names:['T310'],note:'按公开评价的低频偏多走向校正：收敛 60–250 Hz 的浑厚，补回人声与清晰度。没有实验室实测，请按听感微调。'},
        {id:'builtin:d:sennheiser-hd-400u',name:'森海塞尔 HD 400U',scope:'device',source:'builtin',gains:[-.5,-2,-2.5,-1.5,0,.5,1,1.5,1.5,2.5],device_kind:'headphones',match_names:['HD 400U','HD400U','HD-400U'],note:'按公开评价的偏暖、中低频偏厚、高频偏保守走向校正：减轻厚度与拥挤，补足高频。没有实验室实测，请按听感微调。'},
        {id:'builtin:d:earbuds',name:'入耳式耳机 · 起点',scope:'device',source:'builtin',gains:[-1,-2,-2.5,-1,.5,1,1.5,1.5,1,1.5],device_kind:'earbuds',match_names:[],note:'通用起点，仅供参考：按听感微调后另存为我的曲线。'},
        {id:'builtin:d:headphones',name:'头戴式耳机 · 起点',scope:'device',source:'builtin',gains:[-.5,-1.5,-1.5,-.5,.5,1,1,1,1.5,2],device_kind:'headphones',match_names:[],note:'通用起点，仅供参考：按听感微调后另存为我的曲线。'},
        {id:'builtin:d:speaker',name:'音箱 · 起点',scope:'device',source:'builtin',gains:[-1,-1.5,-2,-1,0,.5,1,1,.5,0],device_kind:'speaker',match_names:[],note:'通用起点，仅供参考：按听感微调后另存为我的曲线。'},
        {id:'builtin:d:dac',name:'解码 / 耳放 · 起点',scope:'device',source:'builtin',gains:[0,0,0,0,.5,.5,1,1,.5,0],device_kind:'dac',match_names:[],note:'通用起点，仅供参考：按听感微调后另存为我的曲线。'}
      ]};
      case 'new_uuid':return crypto.randomUUID();
      case 'export_eq_presets':return 'C:/Users/示例/sonora-eq-profiles.json';
      // 一条新曲线 + 一条与本机同 ID 但内容不同的曲线，用来演练导入冲突对话框
      case 'import_eq_presets':return {profiles:[
        {id:'user:u:import-rock',name:'通勤摇滚',scope:'universal',source:'user',gains:[4,5,2,-3,-2,2.5,4,5,3,2],match_names:[],note:''},
        {...fixtureEqProfiles[0],name:'夜间人声（朋友的版本）',gains:[0,1,2,3,4,3,2,1,0,0]}
      ]};
      // 模拟引擎在设备切换后自动套用：改设置并带 eq_auto_match 广播
      case 'fixture_eq_auto_match':{const p=settings.eq_profiles.find(p=>p.id===args.id);settings={...settings,eq:p.gains,active_eq:p.id};emit('settings-updated',{patch:{eq:settings.eq,active_eq:settings.active_eq},settings,eq_auto_match:{device:args.device,profile:p.name,restored:false}});return null;}
      case 'set_eq':state.eq=args.gains;state.eq_enabled=args.enabled;return null;
      case 'is_silent_mode':return false;
      case 'preview_smart_rule':return ['t1','t2'];
      case 'describe_smart_rule':return '测试规则';
      default:return null;
    }
  }}};
  setInterval(()=>{if(state.playing)state.position_ms=Math.min(state.duration_ms,state.position_ms+200);},200);
  if(query.has('measure')){
    let previous=0,samples=[];
    const measure=now=>{
      if(!document.hidden && state.playing && !document.querySelector('#np-full')?.hidden){
        if(previous && samples.length<360)samples.push(now-previous);
        previous=now;
        if(samples.length===360){
          const ordered=[...samples].sort((a,b)=>a-b);
          document.documentElement.dataset.fixtureFrames=JSON.stringify({frames:samples.length,mean:samples.reduce((a,b)=>a+b,0)/samples.length,p95:ordered[Math.floor(ordered.length*.95)],over33:samples.filter(v=>v>33.4).length});
          return;
        }
      }else previous=0;
      requestAnimationFrame(measure);
    };requestAnimationFrame(measure);
  }
})();`;
const cover = '<svg xmlns="http://www.w3.org/2000/svg" width="400" height="400"><defs><linearGradient id="a"><stop stop-color="#4f307e"/><stop offset="1" stop-color="#c063a6"/></linearGradient></defs><rect width="400" height="400" fill="url(#a)"/><circle cx="200" cy="180" r="100" fill="none" stroke="#d4b3ff" stroke-width="8"/><path d="M50 320h300M200 80v200" stroke="#ffffff" stroke-opacity=".3" stroke-width="4"/><text x="200" y="345" text-anchor="middle" fill="white" font-size="26">Sonora</text></svg>';
createServer((req,res)=>{
  const url=new URL(req.url,'http://127.0.0.1');
  if(url.pathname==='/motion-preview-audit.js'){res.setHeader('Content-Type','text/javascript; charset=utf-8');res.end(readFileSync(new URL('./motion-preview-audit.js',import.meta.url)));return;}
  if(url.pathname==='/fixture-cover.svg' && url.searchParams.get('palette')==='reference-cover'){res.setHeader('Content-Type','image/png');res.end(readFileSync(new URL('../artifacts/background-refinement-20261018/reference-cover.png',import.meta.url)));return;}
  if(url.pathname==='/fixture-cover.svg'){
    const amber=url.searchParams.get('palette')==='amber-cover',coast=url.searchParams.get('palette')==='coast-cover';
    const artwork=`<svg xmlns="http://www.w3.org/2000/svg" width="800" height="800"><defs><linearGradient id="sky" x2="0" y2="1"><stop stop-color="${amber?'#4d2c32':'#183d47'}"/><stop offset="1" stop-color="${amber?'#bd794d':'#5d9392'}"/></linearGradient></defs><path fill="url(#sky)" d="M0 0h800v800H0z"/><circle cx="${amber?550:520}" cy="295" r="78" fill="${amber?'#efc58d':'#c0d6c1'}"/><path d="M0 425Q210 335 410 440T800 410V800H0Z" fill="${amber?'#624048':'#264c52'}"/><path d="M0 540Q200 440 420 540T800 510V800H0Z" fill="${amber?'#ac795e':'#4d7775'}"/><path d="M0 680Q300 500 800 640V800H0Z" fill="${amber?'#d0a17d':'#b9bb9d'}"/><path d="M0 548Q200 450 420 548T800 518" fill="none" stroke="${amber?'#e7b88d':'#d4d6b8'}" stroke-opacity=".5" stroke-width="2"/><text x="58" y="92" fill="#f1eadc" font-family="Georgia,serif" font-size="23" letter-spacing="8">${amber?'AMBER':'TIDELINES'}</text><text x="60" y="130" fill="#efeadb" opacity=".65" font-family="sans-serif" font-size="10" letter-spacing="4">SONORA ENSEMBLE / 2026</text><path d="M60 722h680" stroke="#f1eadc" opacity=".5"/><text x="60" y="753" fill="#f1eadc" font-family="sans-serif" font-size="10" letter-spacing="4">${amber?'BEFORE THE SUN GOES DOWN':'LETTERS FROM THE COAST'}</text></svg>`;
    res.setHeader('Content-Type','image/svg+xml');res.end(amber||coast?artwork:cover);return;}
  if(url.pathname==='/fixture-video.mp4'){
    const bytes=readFileSync(new URL('../artifacts/all-features-20261015/continue-fixtures/videos/QA-MV.mp4',import.meta.url));
    res.setHeader('Content-Type','video/mp4');res.setHeader('Accept-Ranges','bytes');
    const range=req.headers.range?.match(/^bytes=(\d+)-(\d*)$/);
    if(range){const start=Number(range[1]),end=Math.min(Number(range[2])||bytes.length-1,bytes.length-1);res.writeHead(206,{'Content-Range':`bytes ${start}-${end}/${bytes.length}`,'Content-Length':end-start+1});res.end(bytes.subarray(start,end+1));}
    else {res.setHeader('Content-Length',bytes.length);res.end(bytes);}return;
  }
  if(url.pathname.startsWith('/video-fixture-frame/')){const b=readFileSync(new URL('../artifacts/video-rewrite-20261021/probe-frame.bin',import.meta.url));b.writeBigUInt64LE(BigInt(Date.now()),8);res.setHeader('Cache-Control','no-store');res.end(b);return;}
  const path=resolve(root,'.'+decodeURIComponent(url.pathname==='/'?'/index.html':url.pathname));
  if(!path.startsWith(resolve(root)+sep)){res.writeHead(403);res.end();return;}
  try{
    let contents=readFileSync(path);const ext=extname(path);
    res.setHeader('Content-Type',({'.html':'text/html; charset=utf-8','.js':'text/javascript; charset=utf-8','.css':'text/css; charset=utf-8','.svg':'image/svg+xml'})[ext]||'application/octet-stream');
    res.setHeader('Cache-Control','no-store');
    if(ext==='.html')contents=contents.toString().replace('<head>','<head><script>'+fixture.replace('/* VIDEO_PREVIEW_FIXTURE */',readFileSync(new URL('./video-preview-fixture.js',import.meta.url),'utf8'))+'</script>');
    if(ext==='.html' && url.searchParams.has('motionAudit'))contents=contents.replace('</body>','<script type="module" src="/motion-preview-audit.js"></script></body>');
    res.end(contents);
  }catch{res.writeHead(404);res.end();}
}).listen(Number(process.env.SONORA_PREVIEW_PORT)||47831,'127.0.0.1',()=>console.log('Isolated UI fixture server ready'));
