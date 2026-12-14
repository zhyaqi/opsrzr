"use strict";

const tauri = window.__TAURI__;
const card = document.getElementById("toast");
const dpi = document.getElementById("dpi");
const meta = document.getElementById("meta");
let hideTimer = null;
let fadeTimer = null;

function render(change) {
  clearTimeout(hideTimer);
  clearTimeout(fadeTimer);
  card.classList.remove("on");
  dpi.textContent = `${change.dpi.x} DPI`;
  meta.textContent = `${change.name} · Stage ${change.stages.active}/${change.stages.stages.length}`;

  requestAnimationFrame(() => {
    requestAnimationFrame(() => card.classList.add("on"));
  });
  hideTimer = setTimeout(() => {
    card.classList.remove("on");
    fadeTimer = setTimeout(() => {
      tauri.core.invoke("hide_dpi_toast").catch(() => {});
    }, 160);
  }, 2400);
}

tauri.event.listen("dpi-toast", (event) => render(event.payload));
tauri.core.invoke("get_dpi_toast").then((change) => {
  if (change) render(change);
});
