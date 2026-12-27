const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
export { invoke, listen };

export const mac = navigator.userAgent.includes("Mac");
document.documentElement.dataset.os = mac ? "mac" : "win";

export const $ = (id) => document.getElementById(id);

/** Builds an element. Text is always set as text: names come from other devices. */
export function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

export function size(bytes) {
  const units = ["bytes", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (bytes >= 999.5 && i < units.length - 1) { bytes /= 1000; i++; }
  return `${i > 1 && bytes < 10 ? bytes.toFixed(1).replace(".0", "") : Math.round(bytes)} ${units[i]}`;
}

/** Estimates the time left from the speed over the last few seconds. */
export function timer() {
  let points = [];
  return {
    reset() { points = []; },
    left(done, total) {
      const now = performance.now();
      if (points.length && done < points.at(-1).done) points = [];
      points.push({ now, done });
      while (points.length > 2 && now - points[0].now > 5000) points.shift();
      const { now: then, done: before } = points[0];
      if (now - then < 1500 || done <= before) return "";
      const seconds = ((total - done) / (done - before)) * ((now - then) / 1000);
      if (seconds < 5) return ", a few seconds left";
      if (seconds < 55) return `, about ${Math.ceil(seconds / 5) * 5} seconds left`;
      const minutes = Math.round(seconds / 60);
      return minutes < 90 ? `, about ${Math.max(1, minutes)} minute${minutes > 1 ? "s" : ""} left` : `, about ${Math.round(minutes / 60)} hours left`;
    },
  };
}

/** Answers a request from the keyboard. Like the buttons, it does nothing for
    the first moment, so a key meant for something else is not an answer. */
export function shortcuts(incoming) {
  let id = null;
  let since = 0;
  const armed = () => {
    const now = incoming();
    if (now?.phase !== "asking") { id = null; return null; }
    if (now.id !== id) { id = now.id; since = performance.now(); }
    return performance.now() - since >= 700 ? now : null;
  };
  listen("state", () => setTimeout(armed));
  addEventListener("keydown", (event) => {
    if (event.repeat || !(mac ? event.metaKey : event.ctrlKey)) return;
    // Not while writing, or with a question open: the key is meant for that.
    if (event.target.closest?.("input:not([type]), textarea") || document.querySelector("dialog[open]")) return;
    const accept = { Enter: true, Backspace: false }[event.key];
    const now = accept === undefined ? null : armed();
    if (!now) return;
    event.preventDefault();
    invoke("answer", { id: now.id, accept, always: accept && Boolean($("always")?.checked) });
  });
}
