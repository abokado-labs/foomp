// Installs an older Foomp on Windows, lets it update itself from a feed on this
// machine, and looks at what is left. For throwaway machines only: it installs
// Foomp and changes the firewall. The key it signs with is made on the spot.
import { execFileSync, spawn } from "node:child_process";
import { copyFileSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";

const work = join(process.env.RUNNER_TEMP, "update");
const app = join(process.env.LOCALAPPDATA, "Foomp", "foomp.exe");
const feed = "http://127.0.0.1:8123";
const [older, newer] = ["98.0.0", "98.0.1"];
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const tauri = (...args) => execFileSync("npx", ["--yes", "@tauri-apps/cli@2.13.1", ...args], { stdio: "inherit", shell: true });
const shell = (command) => execFileSync("powershell", ["-NoProfile", "-Command", command], { encoding: "utf8" }).trim();

let failed = 0;
function check(what, ok) {
  console.log(`${ok ? "ok      " : "FAILED  "}${what}`);
  if (!ok) failed++;
}
async function until(what, seconds, test) {
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await sleep(1000)) {
    const found = await Promise.resolve().then(test).catch(() => null);
    if (found) return found;
  }
  throw new Error(`Waited ${seconds} seconds for: ${what}`);
}

mkdirSync(work, { recursive: true });
const key = join(work, "key");
tauri("signer", "generate", "--ci", "-w", key);
function build(version) {
  const config = join(work, `${version}.json`);
  const updater = { pubkey: readFileSync(`${key}.pub`, "utf8").trim(), endpoints: [`${feed}/latest.json`], dangerousInsecureTransportProtocol: true };
  writeFileSync(config, JSON.stringify({ version, plugins: { updater } }));
  tauri("build", "--bundles", "nsis", "--config", config);
  const folder = "target/release/bundle/nsis";
  const name = readdirSync(folder).find((file) => file.includes(version) && file.endsWith("-setup.exe"));
  copyFileSync(join(folder, name), join(work, name));
  rmSync(join(folder, name));
  return name;
}
const [from, to] = [build(older), build(newer)];
tauri("signer", "sign", "-f", key, "-p", '""', join(work, to));

const version = () => shell(`(Get-Item '${app}').VersionInfo.ProductVersion`);
const rules = () => shell(`Get-NetFirewallApplicationFilter -Program '${app}' -ErrorAction Ignore | Get-NetFirewallRule | ForEach-Object { "$($_.InstanceID) $($_.Action) $($_.Enabled)" }`);
const running = () => shell("(Get-Process foomp -ErrorAction Ignore).Id -join ' '");
const listening = () => shell("(Get-NetTCPConnection -LocalPort 53317 -State Listen -ErrorAction Ignore).OwningProcess | Select-Object -First 1");
const entry = () => shell("(Get-Item -LiteralPath 'Registry::HKEY_CURRENT_USER\\Software\\Classes\\*\\shell\\Foomp\\command' -ErrorAction Ignore).GetValue('')");

const asked = [];
const server = createServer((request, response) => {
  asked.push(request.url);
  if (request.url === "/latest.json") {
    const signature = readFileSync(join(work, `${to}.sig`), "utf8").trim();
    response.end(JSON.stringify({ version: newer, platforms: { "windows-x86_64": { signature, url: `${feed}/${to}` } } }));
  } else if (request.url === `/${to}`) response.end(readFileSync(join(work, to)));
  else response.writeHead(404).end();
}).listen(8123, "127.0.0.1");

// What the page says about itself, asked through the browser's own debugger.
async function ask(expression) {
  for (const page of await (await fetch("http://127.0.0.1:9222/json/list")).json()) {
    const socket = new WebSocket(page.webSocketDebuggerUrl);
    const value = await new Promise((done, fail) => {
      setTimeout(() => fail(new Error("no answer")), 5000);
      socket.onerror = () => fail(new Error("no debugger"));
      socket.onopen = () => socket.send(JSON.stringify({ id: 1, method: "Runtime.evaluate", params: { expression } }));
      socket.onmessage = ({ data }) => done(JSON.parse(data).result?.result?.value);
    }).finally(() => socket.close());
    if (value) return value;
  }
}

try {
  execFileSync(join(work, from), ["/S"]);
  await until("the older version", 30, () => version().startsWith(older));
  check(`installed ${version()}`, true);
  execFileSync(app, ["--allow-firewall"]);
  const before = rules();
  // As when started at login: the new version must show itself all the same.
  // The variable for this is not heeded in a program run as administrator.
  shell(`$key = 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Edge\\WebView2\\AdditionalBrowserArguments'; New-Item $key -Force | Out-Null; Set-ItemProperty $key 'foomp.exe' '--remote-debugging-port=9222'`);
  spawn(app, ["--hidden"], { detached: true, stdio: "ignore" }).unref();
  const text = await until("the offer", 90, () => ask(`document.querySelector("#banner")?.dataset.kind === "update" && document.querySelector("#banner-text").textContent`));
  check(`offered: ${text}`, text.includes(newer));
  const old = running();
  await ask(`document.querySelector("#banner-go").click(), true`);
  await until("the newer version", 120, () => version().startsWith(newer));
  check(`updated itself to ${version()}`, true);
  await until("the app to start again", 60, () => running() && running() !== old && listening() === running());
  check("the new version runs and listens", true);
  const line = shell("(Get-CimInstance Win32_Process -Filter \"Name='foomp.exe'\").CommandLine");
  check(`started to be seen: ${line}`, !line.includes("--hidden"));
  check(`the firewall rule is the same: ${rules()}`, before.includes("Allow True") && rules() === before);
  check(`right-click entry: ${entry()}`, entry() === `"${app}" "%1"`);
  check("no installer left open", shell(`(Get-Process | Where-Object { $_.Path -like '*-setup.exe' }).Count`) === "0");
  await sleep(12000);
  check("nothing newer is offered again", asked.filter((url) => url === `/${to}`).length === 1);
} catch (error) {
  check(error.message, false);
  console.log(shell("Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | ForEach-Object { $_.CommandLine } | Select-Object -First 2"));
  console.log(shell(`Start-Process '${app}'; Start-Sleep 5; Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes; $id = (Get-Process foomp).Id; $A = [Windows.Automation.AutomationElement]; $all = [Windows.Automation.TreeScope]::Descendants; $mine = New-Object Windows.Automation.PropertyCondition($A::ProcessIdProperty, $id); foreach ($w in $A::RootElement.FindAll([Windows.Automation.TreeScope]::Children, $mine)) { "window: $($w.Current.Name)"; foreach ($e in $w.FindAll($all, [Windows.Automation.Condition]::TrueCondition)) { "  $($e.Current.ControlType.ProgrammaticName) $($e.Current.Name)" } }`));
  console.log({ asked, running: running(), pages: await fetch("http://127.0.0.1:9222/json/list").then((r) => r.text()).catch(String) });
}
server.close();
shell("Get-Process foomp -ErrorAction Ignore | Stop-Process -Force");
if (failed) process.exit(1);
console.log("All good.");
process.exit(0);
