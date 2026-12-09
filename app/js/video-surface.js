import { convertFileSrc } from "./api.js";

export function createVideoSurface(canvas) {
  let session=null, frame=0, serial=0, inFlight=false, disposed=false, drawn=0, started=0,generation=0,paused=false;
  const gl=canvas.getContext("webgl",{alpha:false,antialias:false,depth:false,stencil:false,preserveDrawingBuffer:true});
  let texture, location;
  if(gl){
    const shader=(type,source)=>{const s=gl.createShader(type);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw Error(gl.getShaderInfoLog(s));return s;};
    const program=gl.createProgram();
    gl.attachShader(program,shader(gl.VERTEX_SHADER,"attribute vec2 p;varying vec2 uv;void main(){uv=vec2((p.x+1.0)*0.5,(1.0-p.y)*0.5);gl_Position=vec4(p,0.0,1.0);}"));
    gl.attachShader(program,shader(gl.FRAGMENT_SHADER,"precision mediump float;varying vec2 uv;uniform sampler2D image;void main(){gl_FragColor=vec4(texture2D(image,uv).rgb,1.0);}"));
    gl.linkProgram(program);gl.useProgram(program);
    const vertices=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,vertices);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,1,-1,-1,1,1,1]),gl.STATIC_DRAW);
    location=gl.getAttribLocation(program,"p");gl.enableVertexAttribArray(location);gl.vertexAttribPointer(location,2,gl.FLOAT,false,0,0);
    texture=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,texture);
    gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.LINEAR);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_WRAP_S,gl.CLAMP_TO_EDGE);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_WRAP_T,gl.CLAMP_TO_EDGE);
  }
  const context=gl?null:canvas.getContext("2d",{alpha:false});
  async function tick(epoch=generation){
    if(epoch!==generation)return;
    frame=0;
    if(disposed || !session)return;
    // 暂停时停循环，但"还没画过第一帧"要补一次——否则暂停状态打开的视频是黑屏。
    if(paused && drawn)return;
    if(!document.hidden && !inFlight){
      inFlight=true;const owner=session;
      try{
        const response=await fetch(`${convertFileSrc(owner,"video-frame")}?after=${serial}`,{cache:"no-store"});
        if(response.status===200){
          const bytes=await response.arrayBuffer();
          if(epoch!==generation||owner!==session||bytes.byteLength<16)return;
          const header=new DataView(bytes),width=header.getUint32(0,true),height=header.getUint32(4,true);
          if(width<1||height<1||bytes.byteLength!==16+width*height*4)return;
          serial=Number(header.getBigUint64(8,true));
          const pixels=new Uint8Array(bytes,16);
          if(canvas.width!==width||canvas.height!==height){canvas.width=width;canvas.height=height;gl?.viewport(0,0,width,height);}
          if(gl){gl.bindTexture(gl.TEXTURE_2D,texture);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,width,height,0,gl.RGBA,gl.UNSIGNED_BYTE,pixels);gl.drawArrays(gl.TRIANGLE_STRIP,0,4);}
          else if(context){for(let i=3;i<pixels.length;i+=4)pixels[i]=255;context.putImageData(new ImageData(new Uint8ClampedArray(pixels.buffer,16),width,height),0,0);}
          drawn++;canvas.dataset.frames=String(drawn);canvas.dataset.fps=(drawn/Math.max(.001,(performance.now()-started)/1000)).toFixed(1);
        }
      }catch(error){canvas.dataset.surfaceError=String(error);}
      finally{inFlight=false;if(epoch===generation&&session&&!disposed&&!paused)frame=requestAnimationFrame(()=>tick(epoch));}
      return;
    }
    if(epoch===generation&&session&&!disposed&&!paused)frame=requestAnimationFrame(()=>tick(epoch));
  }
  return {
    start(owner){const epoch=++generation;session=owner;serial=0;drawn=0;paused=false;started=performance.now();cancelAnimationFrame(frame);frame=requestAnimationFrame(()=>tick(epoch));},
    stop(){++generation;session=null;paused=false;cancelAnimationFrame(frame);if(gl){gl.clearColor(0,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);}else context?.clearRect(0,0,canvas.width,canvas.height);},
    // 暂停/隐藏时彻底停掉 rAF 与 fetch：画面停在最后一帧，不再每帧拉一次 204。
    // 一帧都没画过时留出已排队的那个 tick，让它把静帧补上再停。
    pause(){if(paused)return;paused=true;if(!drawn&&session)return;cancelAnimationFrame(frame);frame=0;},
    resume(){if(!paused)return;paused=false;if(session&&!disposed&&!frame)frame=requestAnimationFrame(()=>tick(generation));},
    get paused(){return paused;},
    dispose(){++generation;disposed=true;session=null;paused=false;cancelAnimationFrame(frame);},
  };
}
