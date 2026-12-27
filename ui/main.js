import { $, el, invoke, listen, mac, shortcuts, size, timer } from "./common.js";

let state;
let system = { firewallOpen: true, update: null };
let carrying = false; // files are being dragged over the window
let over = null; // the device under them
const time = timer();

const active = () => ["asking", "pin", "sending"].includes(state?.send?.phase);

function headings() {
  const { send, tray, settings } = state;
  const bytes = tray.reduce((sum, file) => sum + file.size, 0);
  const seen = `Others see you as ${settings.name}.`;
  if (!send) {
    if (!tray.length) return ["Add files or text, then pick a device", seen];
    const count = `${tray.length} ${tray.length === 1 ? "item" : "items"}`;
    const total = tray.some((file) => file.folder) ? "" : `, ${size(bytes)}`;
    if (tray.length === 1 && tray[0].message) return ["Pick a device for your message", seen];
    return ["Drop your files on a device", `${count}${total}. ${seen}`];
  }
  switch (send.phase) {
    case "asking": return [`Waiting for ${send.name}`, send.message ? "" : "Accept the files there to start."];
    case "pin": return [`${send.name} asks for a PIN`, send.wrongPin ? "That PIN is wrong. Try again." : "It's in the settings of the app on that device."];
    case "sending": return [`Sending to ${send.name}`, `${size(send.sent)} of ${size(send.total)}${time.left(send.sent, send.total)}`];
    case "sent": return [`Sent to ${send.name}`, send.message ? "Your message arrived." : `${size(send.total)} arrived.${send.note ? ` ${send.note}` : ""}`];
    default: return [`Couldn't send to ${send.name}`, send.error];
  }
}

function drawing(kind) {
  const device = el("span", `device ${kind}`);
  const screen = el("span", "screen");
  screen.append(el("span", "fill"), el("span", "label"));
  const body = el("span", "body");
  body.append(screen);
  device.append(body);
  if (kind === "pc") device.append(el("span", "neck"), el("span", "foot"));
  if (kind === "laptop") device.append(el("span", "base"));
  return device;
}

function renderDevices() {
  const shelf = $("devices");
  const old = new Map([...shelf.children].map((node) => [node.dataset.id, node]));
  const { send } = state;
  for (const device of state.devices) {
    let node = old.get(device.id);
    if (!node || node.dataset.kind !== device.kind) {
      node?.remove();
      node = el("button", "place");
      node.dataset.id = device.id;
      node.dataset.kind = device.kind;
      node.append(drawing(device.kind), el("span", "name"), el("span", "status"));
      node.onclick = () => sendTo(device.id);
      shelf.append(node);
    }
    old.delete(device.id);
    const mine = send?.target === device.id ? send : null;
    const percent = !mine || mine.phase === "asking" || mine.phase === "pin" ? 0 : mine.phase === "sent" ? 100 : mine.total ? Math.floor((mine.sent / mine.total) * 100) : 0;
    const status = { asking: "Waiting for an answer", pin: "PIN needed", sending: "Receiving", sent: mine?.message ? "Has your message" : "Has your files", failed: "Not sent" }[mine?.phase] ?? "";
    node.querySelector(".name").textContent = device.name;
    node.querySelector(".status").textContent = status;
    node.querySelector(".fill").style.height = `${mine?.phase === "failed" ? 0 : percent}%`;
    node.querySelector(".label").textContent = mine?.phase === "sending" ? `${percent}%` : mine?.phase === "sent" ? "Sent" : "";
    node.setAttribute("aria-label", `Send to ${device.name}${status && `, ${status.toLowerCase()}`}`);
    node.disabled = active();
    node.classList.toggle("over", over === device.id);
  }
  old.forEach((node) => node.remove());
  const none = !state.devices.length;
  $("shelf").classList.toggle("bare", none);
  $("empty").hidden = !none;
  $("empty-text").textContent = state.searching
    ? "Looking for devices on this network…"
    : "No devices found. Open LocalSend or Foomp on the other device, and check that both are on the same network.";
  $("search").disabled = state.searching;
}

let shown = "";
function renderTray() {
  const { tray, send } = state;
  const key = JSON.stringify([tray, active()]);
  if (key !== shown) {
    shown = key;
    $("files").replaceChildren(...tray.map((file, index) => {
      const node = el("div", "file");
      const dot = file.name.lastIndexOf(".");
      const extension = file.folder || file.message || dot < 1 ? "" : file.name.slice(dot + 1, dot + 5).toUpperCase();
      const text = el("span", "file-text");
      const name = el("span", "file-name", file.name);
      name.title = file.name;
      text.append(name, el("span", "file-size", file.folder ? "Folder" : file.message ? "Text" : size(file.size)));
      node.append(el("span", file.folder ? "badge folder" : file.message ? "badge message" : "badge", file.message ? "Aa" : extension), text);
      if (!active()) {
        const remove = el("button", "remove", "×");
        remove.setAttribute("aria-label", `Remove ${file.name}`);
        remove.onclick = () => run("remove_file", { index });
        node.append(remove);
      }
      return node;
    }));
  }
  const phase = send?.phase;
  const pin = phase === "pin";
  if ($("pin").hidden === pin) {
    $("pin").hidden = !pin;
    $("pin-input").value = "";
    if (pin) $("pin-input").focus();
  }
  $("files").hidden = pin || !tray.length;
  $("tray-empty").hidden = tray.length > 0;
  $("add").hidden = active() || phase === "sent";
  if ($("add").hidden) toggleAdd(false);
  $("phone").hidden = !tray.length || active() || phase === "sent";
  $("cancel").hidden = !active();
  $("again").hidden = phase !== "sent";
  $("done").hidden = phase !== "sent";
  $("tray").classList.toggle("ready", tray.length > 0 && !active());
}

function when(seconds) {
  const date = new Date(seconds * 1000);
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(date).setHours(0, 0, 0, 0)) / 86400000);
  if (days <= 0) return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return days === 1 ? "yesterday" : date.toLocaleDateString([], { day: "numeric", month: "short" });
}

// Rebuilt only when something changed: a click is lost when its button is
// replaced between press and release, and progress arrives many times a second.
let shownRecent = "";
function renderRecent() {
  const key = JSON.stringify([state.recent, new Date().toDateString()]);
  if (key === shownRecent) return;
  shownRecent = key;
  const rows = state.recent.map((item, index) => {
    const row = el(item.path ? "button" : "div", "recent-row");
    row.append(el("span", "recent-what", item.what), el("span", "recent-who", `${item.sent ? "To" : "From"} ${item.device}, ${when(item.at)}`));
    if (item.path) {
      row.title = mac ? "Show in Finder" : "Show in folder";
      row.onclick = () => run("show_recent", { index });
    }
    return row;
  });
  $("recent-list").replaceChildren(...(rows.length ? rows : [el("p", "hint", "Files you send or receive are listed here.")]));
}

let shownAddresses = "";
function renderAddresses() {
  const key = JSON.stringify(state.settings.addresses);
  if (key === shownAddresses) return;
  shownAddresses = key;
  $("addresses-part").hidden = !state.settings.addresses.length;
  $("addresses").replaceChildren(...state.settings.addresses.map((address) => {
    const row = el("div", "row");
    const remove = el("button", "", "Remove");
    remove.type = "button";
    remove.setAttribute("aria-label", `Remove ${address}`);
    remove.onclick = () => run("remove_address", { address });
    row.append(el("span", "", address), remove);
    return row;
  }));
}

let shownQr = "";
function renderShare() {
  const { share } = state;
  const dialog = $("share-dialog");
  if (!share) { shownQr = ""; if (dialog.open) dialog.close(); return; }
  if (share.url !== shownQr) {
    shownQr = share.url;
    const margin = 4;
    const side = share.qrSize + 2 * margin;
    $("qr").setAttribute("viewBox", `${-margin} ${-margin} ${side} ${side}`);
    $("qr").firstElementChild.setAttribute("d", share.qr);
    $("share-what").textContent = share.what;
  }
  $("share-count").textContent = share.fetched ? `${share.fetched} of ${share.count} fetched` : "";
  if (!dialog.open) dialog.showModal();
}

let later = ""; // the banner the user put off
function renderBanner() {
  const banner = system.update
    ? ["update", `Foomp ${system.update} is ready.`, "Restart and update"]
    : !system.firewallOpen
      ? ["firewall", "Windows Firewall may keep other computers from sending to this one.", "Let them in"]
      : null;
  $("banner").hidden = !banner || later === banner[0];
  if (!banner) return;
  $("banner").dataset.kind = banner[0];
  $("banner-text").textContent = banner[1];
  $("banner-go").textContent = banner[2];
}

let shownTrusted = "";
function renderTrusted() {
  $("save-dir").textContent = state.settings.saveDir;
  renderAddresses();
  const key = JSON.stringify(state.settings.trusted);
  if (key === shownTrusted) return;
  shownTrusted = key;
  $("trusted-part").hidden = !state.settings.trusted.length;
  $("trusted").replaceChildren(...state.settings.trusted.map((device) => {
    const row = el("div", "row");
    const remove = el("button", "", "Ask again");
    remove.type = "button";
    remove.onclick = () => run("stop_trusting", { id: device.id });
    row.append(el("span", "", device.name), remove);
    return row;
  }));
}

function render(next) {
  state = next;
  if (state.send?.phase !== "sending") time.reset();
  const [heading, summary] = headings();
  if ($("heading").textContent !== heading) $("heading").textContent = heading;
  $("summary").textContent = summary;
  $("problem").hidden = !state.problem;
  $("problem").textContent = state.problem ?? "";
  renderDevices();
  renderTray();
  renderShare();
  if (!$("recent").hidden) renderRecent();
  if ($("settings").open) renderTrusted();
}

let noticeTimer;
function notice(text) {
  $("notice").textContent = text;
  $("notice").hidden = false;
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => { $("notice").hidden = true; }, 6000);
}

const run = (command, args) => invoke(command, args).catch((error) => notice(String(error)));

function sendTo(id) {
  if (active()) return;
  if (!state.tray.length) return toggleAdd(true);
  run("send", { id });
}

const deviceAt = (x, y) => document.elementFromPoint(x, y)?.closest(".place:not(:disabled)")?.dataset.id ?? null;

function hover(id) {
  over = id;
  document.body.classList.toggle("carrying", carrying);
  for (const node of $("devices").children) node.classList.toggle("over", node.dataset.id === id);
}

// Files dragged in from Finder or Explorer.
listen("tauri://drag-over", ({ payload }) => { carrying = true; hover(pointOf(payload)); });
listen("tauri://drag-leave", () => { carrying = false; hover(null); });
listen("tauri://drag-drop", async ({ payload }) => {
  const id = pointOf(payload);
  carrying = false;
  hover(null);
  if (active()) return notice("Wait until the current transfer is finished.");
  await run("add_files", { paths: payload.paths });
  if (id) run("send", { id });
});
// macOS reports points, Windows reports pixels.
function pointOf({ position }) {
  const scale = mac ? 1 : devicePixelRatio;
  return deviceAt(position.x / scale, position.y / scale);
}

// Files dragged from the tray to a device.
$("tray").onpointerdown = (down) => {
  if (down.button !== 0 || active() || !state.tray.length || down.target.closest("button, input")) return;
  const ghost = $("ghost");
  const move = (event) => {
    if (ghost.hidden && Math.hypot(event.clientX - down.clientX, event.clientY - down.clientY) < 6) return;
    carrying = true;
    ghost.hidden = false;
    ghost.textContent = state.tray.length === 1 ? state.tray[0].name : `${state.tray.length} items`;
    ghost.style.transform = `translate(${event.clientX + 12}px, ${event.clientY + 12}px)`;
    hover(deviceAt(event.clientX, event.clientY));
  };
  const stop = (event) => {
    removeEventListener("pointermove", move);
    removeEventListener("pointerup", stop);
    removeEventListener("pointercancel", stop);
    const id = event.type === "pointerup" && carrying ? deviceAt(event.clientX, event.clientY) : null;
    carrying = false;
    ghost.hidden = true;
    hover(null);
    if (id) sendTo(id);
  };
  addEventListener("pointermove", move);
  addEventListener("pointerup", stop);
  addEventListener("pointercancel", stop);
};

function toggleAdd(open) {
  if ($("add-menu").hidden === !open) return;
  $("add-menu").hidden = !open;
  $("add").setAttribute("aria-expanded", open);
  if (open) $("add-files").focus();
}
$("add").onclick = () => toggleAdd($("add-menu").hidden);
$("add-files").onclick = () => { toggleAdd(false); run("pick_files"); };
$("add-folder").onclick = () => { toggleAdd(false); run("pick_folder"); };
$("add-text").onclick = () => {
  toggleAdd(false);
  $("text-input").value = "";
  $("text-error").hidden = true;
  $("text-dialog").showModal();
};
$("add-menu").onkeydown = (event) => {
  const items = [...$("add-menu").children];
  const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
  if (step) items[(items.indexOf(document.activeElement) + step + items.length) % items.length].focus();
};
$("text-cancel").onclick = () => $("text-dialog").close();
$("text-form").onsubmit = async (event) => {
  event.preventDefault();
  try {
    await invoke("add_text", { text: $("text-input").value });
    $("text-dialog").close();
  } catch (error) {
    $("text-error").textContent = String(error);
    $("text-error").hidden = false;
  }
};
// Text pasted anywhere else goes into the tray. macOS only offers Paste there
// when "beforepaste" is handled.
const typing = (event) => event.target.closest?.("input, textarea") || document.querySelector("dialog[open]");
addEventListener("beforepaste", (event) => { if (!typing(event)) event.preventDefault(); });
addEventListener("paste", (event) => {
  if (typing(event)) return;
  const text = event.clipboardData?.getData("text/plain");
  if (text?.trim()) run("add_text", { text });
});

$("phone").onclick = async () => {
  $("phone").disabled = true;
  await run("share");
  $("phone").disabled = false;
};
$("share-stop").onclick = () => $("share-dialog").close();
$("share-dialog").onclose = () => { if (state.share) run("stop_share"); };

async function refreshSystem() {
  system = await invoke("system_state");
  renderBanner();
}
async function openFirewall(report) {
  try {
    await invoke("open_firewall");
    await refreshSystem();
  } catch (error) { report(String(error)); }
}
$("banner-later").onclick = () => { later = $("banner").dataset.kind; renderBanner(); };
$("banner-go").onclick = async () => {
  $("banner-go").disabled = true;
  if ($("banner").dataset.kind === "update") {
    $("banner-text").textContent = "Downloading the update…";
    await run("install_update");
    renderBanner();
  } else await openFirewall(notice);
  $("banner-go").disabled = false;
};

const helpError = (text) => { $("help-error").textContent = text; $("help-error").hidden = !text; };
$("help-button").onclick = $("device-button").onclick = async () => {
  helpError("");
  $("address").value = "";
  await refreshSystem();
  $("help-mac").hidden = !mac;
  $("help-firewall").textContent = mac
    ? "On a Windows computer, let Foomp or LocalSend through its firewall."
    : system.firewallOpen ? "This computer's firewall lets Foomp through. Check the other computer's." : "This computer's firewall may keep others out.";
  $("help-open").hidden = mac || system.firewallOpen;
  const [first, ...rest] = state.addresses;
  $("own-address").textContent = first ? `This computer's address is ${[first, ...rest].join(" or ")}.` : "This computer is not connected to a network.";
  $("help").showModal();
};
$("help-open").onclick = async () => {
  await openFirewall(helpError);
  $("help-open").hidden = system.firewallOpen;
};
$("help-close").onclick = () => $("help").close();
$("help-form").onsubmit = async (event) => {
  event.preventDefault();
  $("address-add").disabled = true;
  helpError("");
  try {
    await invoke("add_address", { address: $("address").value });
    $("help").close();
  } catch (error) { helpError(String(error)); }
  $("address-add").disabled = false;
};
$("cancel").onclick = () => run("cancel_send");
$("again").onclick = () => run("finish_send", { keepFiles: true });
$("done").onclick = () => run("finish_send", { keepFiles: false });
$("search").onclick = () => run("search");
$("pin").onsubmit = (event) => {
  event.preventDefault();
  if ($("pin-input").value.trim()) run("enter_pin", { pin: $("pin-input").value.trim() });
};

function toggleRecent(open) {
  $("recent").hidden = !open;
  $("recent-button").setAttribute("aria-expanded", open);
  if (open) renderRecent();
}
$("recent-button").onclick = () => toggleRecent($("recent").hidden);
addEventListener("pointerdown", (event) => { if (!event.target.closest("#recent, #recent-button")) toggleRecent(false); if (!event.target.closest("#add-menu, #add")) toggleAdd(false); });
addEventListener("keydown", (event) => { if (event.key === "Escape") { toggleRecent(false); toggleAdd(false); } });

$("settings-button").onclick = async () => {
  await refreshSystem();
  $("login").checked = system.startsAtLogin;
  $("updates").checked = state.settings.checkUpdates;
  $("updates-row").hidden = !system.updates;
  $("version").textContent = `Version ${system.version}`;
  $("name").value = state.settings.name;
  $("own-pin").value = state.settings.pin ?? "";
  $("settings-error").hidden = true;
  $("background").textContent = `Foomp stays in the ${mac ? "menu bar" : "taskbar corner"} when you close its window, so files can still arrive.`;
  renderTrusted();
  $("settings").showModal();
};
$("choose").onclick = () => run("pick_save_dir");
$("licenses").onclick = () => run("show_licenses");
$("settings-cancel").onclick = () => $("settings").close();
$("settings-form").onsubmit = async (event) => {
  event.preventDefault();
  $("settings-save").disabled = true;
  try {
    await invoke("change_settings", { name: $("name").value, pin: $("own-pin").value || null });
    await invoke("change_system", { startAtLogin: $("login").checked, checkUpdates: $("updates").checked });
    $("settings").close();
  } catch (error) {
    $("settings-error").textContent = String(error);
    $("settings-error").hidden = false;
  }
  $("settings-save").disabled = false;
};

addEventListener("contextmenu", (event) => { if (!event.target.closest("input, textarea")) event.preventDefault(); });
shortcuts(() => state?.incoming);
await listen("update", refreshSystem);
await listen("state", ({ payload }) => render(payload));
render(await invoke("state"));
refreshSystem();
