// Opt-in fixture only. Exercises actual UI handlers and samples intermediate
// frames; it never runs against a native profile or ships with app/.
const $ = selector => document.querySelector(selector);
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const trigger = selector => { const node = $(selector); if (!node) throw new Error(`Missing ${selector}`); node.click(); };
const button = document.createElement("button");
button.textContent = "运行动效回归";
button.id = "motion-audit-run";
button.style.cssText = "position:fixed;right:12px;bottom:100px;z-index:9000;padding:8px;background:#243d35;color:white;border:1px solid #9ac8ad;border-radius:6px";
document.body.append(button);
button.onclick = async () => {
  button.disabled = true;
  const report = { checks: [], errors: [], frames: [], complete: false };
  const check = (name, passed, detail) => { report.checks.push({ name, passed, detail }); if (!passed) report.errors.push(name); };
  let phase = "initial", sampling = true;
  const sample = () => {
    if (!sampling) return;
    const active = [...document.querySelectorAll(".view.active")].filter(n => getComputedStyle(n).position !== "absolute");
    report.frames.push({ phase, at: performance.now(), views: active.map(n => ({ id: n.id, opacity: Number(getComputedStyle(n).opacity) })), flights: document.querySelectorAll(".cover-flight").length });
    requestAnimationFrame(sample);
  };
  requestAnimationFrame(sample);
  try {
    for (let i = 0; i < 50 && !$("#track-tbody tr[data-id]"); i++) await wait(100);
    const row = $("#track-tbody tr[data-id='t45']") || $("#track-tbody tr[data-id]");
    row.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    await wait(500);
    trigger("#np-open"); await wait(550);
    for (const mode of ["cover", "vinyl", "disc", "halo", "letter", "skin", "large"]) {
      phase = `mode-${mode}`;
      trigger("#np-full [popovertarget='npf-background-panel']");
      trigger(`[data-fullscreen-choice='${mode}']`); await wait(450);
      const cover = $(".listening-cover");
      if (!$("#np-full").classList.contains("listening-compact")) {
        // Large/image modes expose compact state through opening the queue.
        if (getComputedStyle(cover).display === "none") trigger("#npf-queue");
        else cover.click();
      }
      await wait(500);
      const style = getComputedStyle(cover), rect = cover.getBoundingClientRect();
      check(`${mode}: compact cover stays small`, Math.abs(rect.width - (innerHeight <= 700 ? 56 : 64)) < 1, { width: rect.width, transform: style.transform });
      check(`${mode}: compact cover transform is stable`, style.transform === "none", style.transform);
      if (!$("#queue-panel").hidden) trigger("#npf-queue");
      else cover.click();
      await wait(500);
      check(`${mode}: expanded state restored`, !$("#np-full").classList.contains("listening-compact"));
    }
    phase = "rapid-cover-toggle";
    trigger("#np-full [popovertarget='npf-background-panel']"); trigger("[data-fullscreen-choice='vinyl']"); await wait(450);
    for (let i = 0; i < 10; i++) { trigger(".listening-cover"); await wait(35); }
    await wait(550);
    check("rapid cover toggles settle expanded", !$("#np-full").classList.contains("listening-compact"));
    phase = "rapid-queue-toggle";
    for (let i = 0; i < 10; i++) { trigger("#npf-queue"); await wait(35); }
    await wait(700);
    check("queue closes after even toggles", $("#queue-panel").hidden && !document.body.classList.contains("queue-open"));
    phase = "rapid-full-toggle";
    for (let i = 0; i < 6; i++) { trigger("#btn-npf-close"); await wait(35); trigger("#np-open"); await wait(35); }
    await wait(600);
    check("old full-page close cannot hide reopened player", !$("#np-full").hidden && document.body.classList.contains("listening-open"));
    check("one or zero flight ghosts", document.querySelectorAll(".cover-flight").length === 0);
    check("CSS record rotation survives full-page toggles", getComputedStyle($(".record")).animationName === "record-turn" && $(".record").getAnimations().some(a => a.playState === "running"));
    trigger("#btn-npf-close"); await wait(250);
    phase = "navigation";
    for (let i = 0; i < 5; i++) { trigger("#sidebar [data-view='settings']"); await wait(450); trigger(".settings-back"); await wait(450); }
    const navigation = report.frames.filter(f => f.phase === "navigation");
    check("navigation never restarts incoming-page opacity", navigation.every(f => f.views.every(v => v.opacity >= .99)), Math.min(...navigation.flatMap(f => f.views.map(v => v.opacity))));
    const ui = await import("/js/ui.js");
    phase = "modal-interruption";
    let closed = 0;
    for (let i = 0; i < 6; i++) {
      ui.openModal(`Fixture ${i}`, ui.el("div", {}, ui.el("button", {}, "Close")), { onClose: () => closed++ });
      ui.closeModal(); await wait(20);
    }
    ui.openModal("Latest fixture", ui.el("div", {}, ui.el("button", {}, "Close")), { onClose: () => closed++ });
    await wait(400);
    check("old modal end listeners cannot close replacement", !$("#modal-mask").hidden && $("#modal-title").textContent === "Latest fixture");
    check("each replaced modal callback runs once", closed === 6, closed);
    ui.closeModal(); await wait(250);
    check("last modal closes once and releases inert", closed === 7 && $("#modal-mask").hidden && !$("#app").inert, closed);
    phase = "context-menu-interruption";
    for (let i = 0; i < 6; i++) { ui.showContextMenu(300, 160, [{ label: `Fixture ${i}` }]); ui.hideContextMenu(); await wait(20); }
    ui.showContextMenu(300, 160, [{ label: "Latest menu" }]); await wait(250);
    check("old context-menu exit cannot hide replacement", !$("#context-menu").hidden && $("#context-menu").textContent === "Latest menu");
    ui.hideContextMenu(false);
    phase = "final";
    trigger("#np-open"); await wait(550); trigger(".listening-cover"); await wait(500);
  } catch (error) { report.errors.push(error.stack || String(error)); }
  sampling = false;
  report.complete = true;
  document.documentElement.dataset.motionAudit = JSON.stringify(report);
  button.textContent = report.errors.length ? `回归失败 ${report.errors.length}` : `回归通过 ${report.checks.length}`;
  button.disabled = false;
};
