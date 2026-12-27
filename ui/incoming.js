import { $, el, invoke, listen, mac, shortcuts, size, timer } from "./common.js";

let current = "";
let closing;
let arming;
const time = timer();

function button(text, action, primary) {
  const node = el("button", primary ? "primary" : "", text);
  node.onclick = action;
  return node;
}
function parts({ id, name, what, phase, got, total, text, link, error, path, saveDir }, settings) {
  const close = () => invoke("close_incoming", { id });
  const show = path ? [button(mac ? "Show in Finder" : "Show in folder", () => invoke("show_received").then(close, close))] : [];
  const open = link ? [button("Open link", () => invoke("open_link", { id }).then(close, close))] : [];
  const folder = (saveDir ?? settings.saveDir).split(/[\\/]/).filter(Boolean).at(-1);
  switch (phase) {
    case "asking": {
      const decline = button("Decline", () => invoke("answer", { id, accept: false, always: false }));
      decline.title = mac ? "⌘ Delete" : "Ctrl+Backspace";
      const accept = button("Accept", () => invoke("answer", { id, accept: true, always: $("always").checked }), true);
      accept.title = mac ? "⌘ Return" : "Ctrl+Enter";
      return [`${name} wants to send you ${what}`, `${size(total)}, saved to ${folder}`, mac ? [decline, accept] : [accept, decline]];
    }
    case "receiving": return [`Receiving ${what}`, `${size(got)} of ${size(total)}${time.left(got, total)}`, [button("Cancel", close)]];
    case "done": return [`${what} saved`, `From ${name}, in your ${folder} folder`, [button("Close", close), ...show]];
    case "text": return [`${name} sent you a ${link ? "link" : "message"}`, "", [button("Close", close), ...open, button("Copy", copy, true)]];
    default: return [`Not everything arrived from ${name}`, error, [button("Close", close), ...show]];
  }
  function copy() {
    const selection = getSelection();
    selection.selectAllChildren($("text"));
    document.execCommand("copy");
    selection.removeAllRanges();
    close();
  }
}

let asked = null;
function render({ incoming, settings }) {
  asked = incoming;
  if (!incoming) { current = ""; return; }
  const [heading, summary, buttons] = parts(incoming, settings);
  $("summary").textContent = summary;
  $("fill").style.height = `${incoming.phase === "done" ? 100 : incoming.phase === "receiving" && incoming.total ? (incoming.got / incoming.total) * 100 : 0}%`;
  const key = `${incoming.id} ${incoming.phase}`;
  if (key === current) return;
  // Only when something new is asked, so buttons never move under the pointer.
  if (!current.startsWith(incoming.id)) { $("always").checked = false; time.reset(); }
  current = key;
  $("mini").className = `mini ${incoming.kind}`;
  $("heading").textContent = heading;
  $("text").hidden = incoming.phase !== "text";
  $("text").textContent = incoming.text ?? "";
  $("always-row").hidden = incoming.phase !== "asking";
  $("always-text").textContent = `Always accept from ${incoming.name}`;
  $("buttons").replaceChildren(...buttons);
  // A request can appear under the pointer, in place of a message or on top of
  // another app: a click meant for that must not answer it.
  clearTimeout(arming);
  const answers = [...buttons, $("always")];
  const locked = incoming.phase === "asking";
  for (const answer of answers) answer.disabled = locked;
  if (locked) arming = setTimeout(() => { for (const answer of answers) answer.disabled = false; }, 700);
  clearTimeout(closing);
  const { id } = incoming;
  if (incoming.phase === "done") closing = setTimeout(function later() {
    if (document.querySelector("#panel:hover")) closing = setTimeout(later, 3000); else invoke("close_incoming", { id });
  }, 12000);
  invoke("fit_panel", { height: Math.ceil($("panel").getBoundingClientRect().height) });
}

addEventListener("contextmenu", (event) => event.preventDefault());
shortcuts(() => asked);
await listen("state", ({ payload }) => render(payload));
render(await invoke("state"));
