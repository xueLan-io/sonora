// Shared interaction for the global bar, listening view and video control bar.
export function bindVolumePopover(wrap, onMute) {
  const trigger=wrap.querySelector(".volume-trigger");
  trigger.addEventListener("click",event=>{
    event.stopPropagation();
    const open=!wrap.classList.contains("volume-open");
    document.querySelectorAll(".volume-control").forEach(node=>{
      node.classList.remove("volume-open");node.querySelector(".volume-trigger")?.setAttribute("aria-expanded","false");
    });
    wrap.classList.toggle("volume-open",open);trigger.setAttribute("aria-expanded",String(open));
  });
  trigger.addEventListener("contextmenu",event=>{event.preventDefault();onMute();});
  wrap.querySelector(".volume-mute-toggle")?.addEventListener("click",onMute);
  wrap.addEventListener("pointerenter",()=>trigger.setAttribute("aria-expanded","true"));
  wrap.addEventListener("pointerleave",()=>{if(!wrap.classList.contains("volume-open"))trigger.setAttribute("aria-expanded","false");});
  wrap.addEventListener("keydown",event=>{if(event.key==="Escape"){event.stopPropagation();wrap.classList.remove("volume-open");trigger.setAttribute("aria-expanded","false");trigger.focus();}});
}
