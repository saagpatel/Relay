// The whole window, built by Vite and run in jsdom with a stand-in for Tauri:
// where the focus goes, and which roles, names and values a screen reader gets.
// jsdom draws nothing, so colors and the speed graph are not checked here.
import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { JSDOM } from "jsdom";
import { build } from "vite";

const root = fileURLToPath(new URL("..", import.meta.url));
let code;
const opened = [];

before(async () => {
  const outDir = await mkdtemp(join(tmpdir(), "relay-window-"));
  try {
    await build({
      root,
      logLevel: "error",
      build: {
        outDir,
        minify: false,
        lib: { entry: "src/index.tsx", formats: ["iife"], name: "relay", fileName: () => "window.js" },
      },
    });
    code = await readFile(join(outDir, "window.js"), "utf8");
  } finally {
    await rm(outDir, { recursive: true, force: true });
  }
});

after(() => opened.forEach((window) => window.close()));

/** Lets the window finish what the last step started. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

/** A freshly started Relay, and what a person can do and find in it. */
async function openRelay({ folder = "/pretend/received" } = {}) {
  const page = '<!doctype html><body><div id="root"></div></body>';
  const { window } = new JSDOM(page, { runScripts: "outside-only", url: "http://localhost/" });
  opened.push(window);
  const { document } = window;
  if (folder) window.localStorage.setItem("relay:defaultSaveDir", folder);
  const callbacks = [];
  const calls = [];
  /** Commands that fail, by name. */
  const refused = new Set();
  /** Commands whose answer waits for a promise. */
  const late = new Map();
  /** Who listens to which event of the backend. */
  const listeners = {};
  const lock = { required: false };
  const homes = { on: false };
  const answers = {
    start_send: { code: "7-cabin-crane", session_id: "s1", port: 5000 },
    start_receive: "s1",
    "plugin:dialog|open": ["/pretend/one.jpg", "/pretend/two.jpg"],
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    transformCallback: (callback) => callbacks.push(callback) - 1,
    async invoke(command, args) {
      if (command === "plugin:event|listen") listeners[args.event] = callbacks[args.handler];
      // Copied, because objects of another window never count as equal here.
      else calls.push([command, { ...args }]);
      if (late.has(command)) await late.get(command);
      if (refused.has(command)) throw new Error(`${command} refused`);
      if (command === "get_require_post_quantum") return lock.required;
      if (command === "set_require_post_quantum") lock.required = args.required;
      if (command === "get_connect_homes") return homes.on;
      if (command === "set_connect_homes") homes.on = args.on;
      return answers[command] ?? null;
    },
  };
  window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
  window.HTMLCanvasElement.prototype.getContext = () => null;
  window.eval(code);
  await settle();

  const button = (name) => {
    const found = [...document.querySelectorAll("button")].find((b) => b.textContent.trim().startsWith(name));
    assert.ok(found, `no button "${name}"`);
    return found;
  };
  return {
    window,
    document,
    lock,
    homes,
    answers,
    calls,
    refused,
    late,
    find: (selector) => document.querySelector(selector),
    field: (name) => document.querySelector(`input[aria-label="${name}"]`),
    options: () => [...document.querySelectorAll('[role="option"]')],
    has: (text) => document.body.textContent.includes(text),
    /** The text of the focused element, or null when nothing has the focus. */
    focused: () => {
      const element = document.activeElement;
      return element === document.body ? null : element.getAttribute("aria-label") ?? element.textContent.trim();
    },
    async press(name) {
      button(name).focus();
      button(name).click();
      await settle();
    },
    async key(key, more = {}) {
      const event = new window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...more });
      document.activeElement.dispatchEvent(event);
      await settle();
    },
    async type(field, text) {
      field.focus();
      field.value = text;
      field.dispatchEvent(new window.InputEvent("input", { bubbles: true }));
      await settle();
    },
    /** What Tauri says of a drag: "enter", "over", "drop" or "leave". */
    async drag(type, paths) {
      const event = `tauri://drag-${type}`;
      const position = { x: 300, y: 200 };
      listeners[event]({ event, id: 1, payload: type === "leave" ? null : { paths, position } });
      await settle();
    },
    async emit(type, more) {
      listeners["transfer:progress"]({ event: "transfer:progress", id: 1, payload: { type, session_id: "s1", ...more } });
      await settle();
    },
  };
}

const NUMBER = "Transfer code number";
const FIRST = "First word of the transfer code";
const SECOND = "Second word of the transfer code";
const FILES = { files: [{ name: "one.jpg", size: 1024 }, { name: "two.jpg", size: 1024 }] };

async function enterCode(relay) {
  await relay.press("Receive");
  await relay.type(relay.field(NUMBER), "7");
  await relay.type(relay.field(FIRST), "cabin");
  await relay.type(relay.field(SECOND), "crane");
  await relay.press("Connect");
}

function progressAt(percent) {
  return {
    bytes_transferred: percent, bytes_total: 100, speed_bps: 1000, eta_seconds: 1,
    current_file: "one.jpg", percent,
  };
}

test("sending: each new screen's title takes the focus", async () => {
  const relay = await openRelay();
  assert.equal(relay.focused(), null, "nothing takes it when Relay opens");
  await relay.press("Send");
  assert.equal(relay.focused(), "Send Files");
  await relay.press("Select Files");
  assert.match(relay.focused(), /^Select Files/, "the same screen: the focus stays");
  await relay.press("Start Sending");
  assert.equal(relay.focused(), "Transfer Code");
  await relay.emit("stateChanged", { state: "transferring" });
  assert.equal(relay.focused(), "Sending...");
  await relay.emit("transferComplete", { file_count: 2, total_bytes: 100, duration_seconds: 1, average_speed: 100 });
  assert.equal(relay.focused(), "Transfer Complete");
  await relay.press("Done");
  assert.equal(relay.focused(), "Relay");
  await relay.press("Settings");
  assert.equal(relay.focused(), "Settings");
});

test("receiving: the same, and the offer's title also says how much is offered", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  assert.equal(relay.focused(), "Receive Files");
  await relay.key("Escape");
  await enterCode(relay);
  assert.equal(relay.focused(), "Connecting to sender...");
  await relay.emit("fileOffer", FILES);
  assert.equal(relay.focused(), "Incoming Files");
  const described = relay.document.activeElement.getAttribute("aria-describedby");
  assert.equal(relay.document.getElementById(described).textContent, "2 file(s), 2.0 KB");
  await relay.press("Accept");
  await relay.emit("error", { message: "it broke" });
  assert.equal(relay.focused(), "Transfer Failed");
  // The alert says the reason. A description of the title would say it once more.
  assert.match(relay.find('[role="alert"]').textContent, /it broke/);
  assert.equal(relay.document.activeElement.getAttribute("aria-describedby"), null);
});

test("the progress bar has a role, a name and a value", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("transferProgress", progressAt(56.4));
  const bar = relay.find('[role="progressbar"]');
  const read = () => ["aria-label", "aria-valuemin", "aria-valuemax", "aria-valuenow"].map((a) => bar.getAttribute(a));
  assert.deepEqual(read(), ["Transfer progress", "0", "100", "56"]);
  await relay.emit("transferProgress", progressAt(100.4));
  assert.equal(bar.getAttribute("aria-valuenow"), "100");
});

test("suggestions: arrows choose, Enter takes the word and goes on", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  const first = relay.field(FIRST);
  assert.equal(first.getAttribute("role"), "combobox");
  assert.equal(first.getAttribute("aria-expanded"), "false");
  await relay.type(first, "ca");
  assert.equal(first.getAttribute("aria-expanded"), "true");
  const list = relay.document.getElementById(first.getAttribute("aria-controls"));
  assert.equal(list.getAttribute("role"), "listbox");
  const words = relay.options().map((option) => option.textContent);
  assert.equal(words.length, 5);

  const chosen = () => relay.document.getElementById(first.getAttribute("aria-activedescendant"))?.textContent;
  assert.equal(chosen(), undefined);
  await relay.key("ArrowDown");
  await relay.key("ArrowDown");
  assert.equal(chosen(), words[1]);
  assert.deepEqual(relay.options().map((o) => o.getAttribute("aria-selected")), ["false", "true", "false", "false", "false"]);
  assert.equal(relay.focused(), FIRST, "the focus stays in the field");
  await relay.key("Enter");
  assert.equal(first.value, words[1]);
  assert.equal(relay.focused(), SECOND);
});

test("suggestions: Escape closes the list and nothing else, a click still takes a word", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  const first = relay.field(FIRST);
  await relay.type(first, "ca");
  await relay.key("Escape");
  assert.equal(relay.options().length, 0);
  assert.equal(first.value, "ca");
  assert.equal(relay.focused(), FIRST);
  await relay.key("ArrowUp");
  const words = relay.options().map((option) => option.textContent);
  assert.equal(relay.find('[aria-selected="true"]').textContent, words[4], "Up starts at the end");
  relay.options()[0].click();
  await settle();
  assert.equal(first.value, words[0]);
});

test("a typed dash leaves the number field and goes on to the first word", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  await relay.type(relay.field(NUMBER), "7");
  await relay.type(relay.field(NUMBER), "7-");
  assert.equal(relay.field(NUMBER).value, "7");
  assert.equal(relay.focused(), FIRST);
});

test("chosen files claim no size", async () => {
  const relay = await openRelay();
  await relay.press("Send");
  await relay.press("Select Files");
  assert.ok(relay.has("one.jpg") && !relay.has("0 B"));
});

test("Escape on an offer declines it", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("fileOffer", FILES);
  await relay.key("Escape");
  assert.deepEqual(relay.calls.at(-1), ["accept_transfer", { sessionId: "s1", accept: false }]);
  assert.equal(relay.focused(), "Relay");
});

test("Escape closes Settings and leaves an offer that arrived behind it alone", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.key(",", { metaKey: true, ctrlKey: true });
  assert.equal(relay.focused(), "Settings");
  await relay.emit("fileOffer", FILES);
  assert.equal(relay.focused(), "Settings", "the offer waits behind Settings");
  const before = relay.calls.length;

  // Also from one of its fields, where other shortcuts do nothing.
  relay.find("#setting-signal-url").focus();
  await relay.key("Escape");
  assert.equal(relay.focused(), "Incoming Files");
  // The key is still held down.
  await relay.key("Escape", { repeat: true });
  assert.equal(relay.focused(), "Incoming Files");
  assert.equal(relay.calls.length, before, "the backend heard nothing");

  // Now the offer is on top, and a new press is meant for it.
  await relay.key("Escape");
  assert.deepEqual(relay.calls.at(-1), ["accept_transfer", { sessionId: "s1", accept: false }]);
});

test("Escape closes Settings and leaves a waiting code alone", async () => {
  const relay = await openRelay();
  await relay.press("Send");
  await relay.press("Select Files");
  await relay.press("Start Sending");
  await relay.key(",", { metaKey: true, ctrlKey: true });
  const before = relay.calls.length;
  await relay.key("Escape");
  assert.equal(relay.focused(), "Transfer Code");
  assert.ok(relay.has("7-cabin-crane"));
  assert.equal(relay.calls.length, before);
});

test("a transfer that cannot be stopped stays on screen until it can", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("fileOffer", FILES);
  await relay.press("Accept");
  // The offer took its one answer, and the cancel does not arrive.
  relay.refused.add("accept_transfer").add("cancel_transfer");
  const warning = () => relay.find('[role="alert"]')?.textContent ?? "";
  for (const leave of [() => relay.press("Decline"), () => relay.key("Escape")]) {
    await leave();
    assert.match(warning(), /could not be stopped/);
    assert.ok(relay.has("Incoming Files"));
  }
  // Settings makes the screen anew. A second Accept still changes nothing.
  await relay.key(",", { metaKey: true, ctrlKey: true });
  await relay.key("Escape");
  const before = relay.calls.length;
  await relay.press("Accept");
  assert.equal(relay.calls.length, before);
  await relay.emit("transferProgress", progressAt(10));
  await relay.press("Cancel");
  assert.match(warning(), /could not be stopped/);
  relay.refused.clear();
  await relay.press("Try again");
  assert.deepEqual(relay.calls.at(-1), ["cancel_transfer", { sessionId: "s1" }]);
  assert.equal(warning(), "");
  assert.ok(!relay.has("Receiving..."));
});

test("an error ends a transfer for good, whatever older event comes after it", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("error", { message: "it broke" });
  await relay.emit("stateChanged", { state: "connecting" });
  await relay.emit("transferProgress", progressAt(10));
  assert.ok(relay.has("Transfer Failed"));
});

/** Waits until the three tries to cancel an abandoned start are over, and a fourth would be, too. */
const triedThrice = () => new Promise((resolve) => setTimeout(resolve, 1100));

for (const secondIsKnown of [true, false]) {
  const when = secondIsKnown ? "after" : "before";
  test(`a start left early keeps its own way to be stopped, ${when} the next one is known`, async () => {
    const relay = await openRelay();
    let answer;
    relay.late.set("start_receive", new Promise((resolve) => (answer = resolve)));
    relay.refused.add("cancel_transfer");
    await enterCode(relay);
    await relay.key("Escape");
    // Another transfer comes on screen, or is about to.
    let answerSecond = () => {};
    if (!secondIsKnown) relay.late.set("start_send", new Promise((resolve) => (answerSecond = resolve)));
    relay.answers.start_send = { code: "8-cabin-crane", session_id: "s2", port: 5000 };
    for (const name of ["Send", "Select Files", "Start Sending"]) await relay.press(name);
    answer();
    await triedThrice();
    answerSecond();
    await triedThrice();
    assert.ok(relay.has("Waiting for receiver..."), "the second one has the screen");
    assert.match(relay.find('[role="alert"]').textContent, /could not be stopped/);
    relay.refused.clear();
    await relay.press("Try again");
    assert.deepEqual(relay.calls.at(-1), ["cancel_transfer", { sessionId: "s1" }]);
    assert.ok(relay.has("Waiting for receiver..."), "and keeps it");
    assert.equal(relay.find('[role="alert"]'), null);
  });
}

test("the warning goes when the backend says that the transfer has ended", async () => {
  const relay = await openRelay();
  let answer;
  relay.late.set("start_receive", new Promise((resolve) => (answer = resolve)));
  relay.refused.add("cancel_transfer");
  await enterCode(relay);
  await relay.key("Escape");
  answer();
  await triedThrice();
  assert.ok(relay.find('[role="alert"]'));
  assert.equal(relay.calls.filter(([command]) => command === "cancel_transfer").length, 3);
  await relay.emit("error", { message: "it broke" });
  assert.equal(relay.find('[role="alert"]'), null);
});

test("a transfer that is done before the cancel arrives shows that it is done", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("transferProgress", progressAt(99));
  let answer;
  relay.late.set("cancel_transfer", new Promise((resolve) => (answer = resolve)));
  await relay.press("Cancel");
  await relay.emit("transferComplete", {
    file_count: 1, total_bytes: 100, duration_seconds: 1, average_speed: 100,
  });
  const shown = relay.focused();
  answer();
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(relay.focused(), shown);
  assert.ok(!relay.has("Receiving..."));
  assert.notEqual(shown, "Relay");
});

test("a transfer whose end was reported is not called running when the cancel then fails", async () => {
  for (const leave of ["Decline", "Accept"]) {
    const relay = await openRelay();
    await enterCode(relay);
    await relay.emit("fileOffer", FILES);
    let answer;
    relay.late.set("cancel_transfer", new Promise((resolve) => (answer = resolve)));
    relay.refused.add("accept_transfer").add("cancel_transfer");
    await relay.press(leave);
    await relay.emit("error", { message: "it broke" });
    answer();
    await settle();
    assert.ok(relay.has("Transfer Failed") && relay.has("it broke"));
    assert.ok(!relay.has("may still be running"), leave);
  }
});

test("Try again says that it tries, and that it failed, and the focus is never lost", async () => {
  const relay = await openRelay();
  let answer;
  relay.late.set("start_receive", new Promise((resolve) => (answer = resolve)));
  relay.refused.add("cancel_transfer");
  await enterCode(relay);
  await relay.key("Escape");
  relay.answers.start_send = { code: "8-cabin-crane", session_id: "s2", port: 5000 };
  for (const name of ["Send", "Select Files", "Start Sending"]) await relay.press(name);
  answer();
  await triedThrice();
  const cancels = () => relay.calls.filter(([command]) => command === "cancel_transfer").length;
  const before = cancels();
  relay.late.set("cancel_transfer", new Promise((resolve) => (answer = resolve)));
  await relay.press("Try again");
  assert.equal(relay.focused(), "Trying...");
  await relay.press("Trying...");
  assert.equal(cancels(), before + 1, "one try at a time");
  answer();
  await settle();
  assert.match(relay.find('[role="alert"]').textContent, /That did not work/);
  assert.equal(relay.focused(), "Try again");
  relay.refused.clear();
  await relay.press("Try again");
  assert.equal(relay.find('[role="alert"]'), null);
  assert.equal(relay.focused(), "Transfer Code", "the title of the transfer on screen");
});

test("a failed Try again is not told of the next transfer", async () => {
  const relay = await openRelay();
  relay.refused.add("cancel_transfer");
  await enterCode(relay);
  await relay.key("Escape");
  await relay.press("Try again");
  assert.ok(relay.has("That did not work."));
  await relay.emit("error", { message: "it broke" });
  assert.equal(relay.focused(), "Transfer Failed");
  await relay.key("Escape");
  relay.answers.start_receive = "s2";
  await enterCode(relay);
  await relay.key("Escape");
  assert.ok(relay.has("A transfer could not be stopped") && !relay.has("That did not work."));
});

/** The box of "Require post-quantum lock", with what a person does to it and finds around it. */
function lockBox(relay) {
  const box = () => relay.find('input[type="checkbox"]');
  return {
    state: () => (box().indeterminate ? "unknown" : box().checked ? "on" : "off") + (box().getAttribute("aria-disabled") === "true" ? ", locked" : ""),
    async click() {
      box().click();
      await settle();
    },
    /** Relay's window comes to the front. */
    async front() {
      relay.window.dispatchEvent(new relay.window.Event("focus"));
      await settle();
    },
    warned: () => relay.has('The last change to "Require post-quantum lock" is not confirmed'),
  };
}

test("the lock box shows what the backend says, also after another copy changed it", async () => {
  const relay = await openRelay();
  await relay.press("Settings");
  const box = lockBox(relay);
  assert.equal(box.state(), "off");
  await box.click();
  assert.deepEqual([relay.lock.required, box.state()], [true, "on"]);
  relay.lock.required = false;
  await box.front();
  assert.equal(box.state(), "off");
  await relay.press("Close");
  assert.ok(!box.warned());
});

test("without an answer the lock box is neither on nor off, and Relay asks again", async () => {
  const relay = await openRelay();
  relay.refused.add("get_require_post_quantum");
  await relay.press("Settings");
  const box = lockBox(relay);
  await box.click();
  assert.equal(box.state(), "unknown, locked", "a click changes nothing");
  assert.ok(!relay.calls.some(([command]) => command === "set_require_post_quantum"));
  assert.match(relay.find('[role="status"]').textContent, /It is not known whether this is on\./);
  relay.refused.clear();
  await box.front();
  assert.equal(box.state(), "off");
  assert.ok(!relay.has("It is not known whether this is on."));
});

test("while a change of the lock has no answer for long, the box is neither on nor off", async () => {
  const relay = await openRelay();
  await relay.press("Settings");
  const box = lockBox(relay);
  let answer;
  relay.late.set("set_require_post_quantum", new Promise((resolve) => (answer = resolve)));
  relay.find('input[type="checkbox"]').focus();
  await box.click();
  await new Promise((resolve) => setTimeout(resolve, 2100));
  assert.equal(relay.document.activeElement.type, "checkbox", "the box keeps the focus");
  assert.equal(box.state(), "unknown, locked");
  assert.ok(relay.has("Relay is still waiting to hear about the last change, and asks again after that."));
  answer();
  await settle();
  assert.equal(box.state(), "on");
});

test("a change of the lock that fails is told on every screen until one succeeds", async () => {
  const relay = await openRelay();
  await relay.press("Settings");
  const box = lockBox(relay);
  let answer;
  relay.late.set("set_require_post_quantum", new Promise((resolve) => (answer = resolve)));
  relay.refused.add("set_require_post_quantum");
  await box.click();
  await relay.press("Close");
  assert.ok(box.warned(), "it has no answer yet");
  await relay.press("Settings");
  assert.ok(relay.has("Not confirmed yet."));
  await relay.press("Close");
  answer();
  await settle();
  for (const name of ["Send", "Select Files", "Start Sending"]) await relay.press(name);
  assert.ok(relay.has("Waiting for receiver...") && box.warned());
  await relay.key(",", { metaKey: true, ctrlKey: true });
  assert.equal(box.state(), "off", "what holds, not what was clicked");
  assert.ok(!relay.has("Not confirmed yet."));
  assert.match(relay.find('[role="alert"]').textContent, /answered with an error.*set_require_post_quantum refused/);
  await box.click();
  assert.equal(box.state(), "off", "the box goes back");
  relay.refused.clear();
  await box.click();
  assert.equal(box.state(), "on");
  await relay.key("Escape");
  assert.ok(!box.warned());
  assert.equal(relay.find('[role="alert"]'), null);
});

/** Changes the lock setting while the backend is silent, and then starts a transfer. */
async function startDuringAChange(relay, startFiles) {
  await relay.press("Settings");
  let answer;
  relay.late.set("set_require_post_quantum", new Promise((resolve) => (answer = resolve)));
  await lockBox(relay).click();
  await relay.press("Close");
  await startFiles(relay);
  return async () => {
    answer();
    await settle();
  };
}
const sendFiles = async (relay) => {
  for (const name of ["Send", "Select Files", "Start Sending"]) await relay.press(name);
};

for (const [command, startFiles, shown] of [
  ["start_send", sendFiles, "Waiting for receiver..."],
  ["start_receive", enterCode, "Connecting to sender..."],
]) {
  const starts = (relay) => relay.calls.map(([name]) => name).filter((name) => name === command).length;

  test(`${command} waits for a change of the lock, also for one that fails`, async () => {
    for (const fails of [false, true]) {
      const relay = await openRelay();
      if (fails) relay.refused.add("set_require_post_quantum");
      const answer = await startDuringAChange(relay, startFiles);
      assert.equal(starts(relay), 0);
      await answer();
      assert.equal(starts(relay), 1);
      assert.ok(relay.has(shown));
      assert.equal(relay.lock.required, !fails);
    }
  });

  test(`${command} does not go out while a change of the lock stays silent`, async () => {
    const relay = await openRelay();
    const answer = await startDuringAChange(relay, startFiles);
    await new Promise((resolve) => setTimeout(resolve, 2100));
    assert.ok(relay.has("Relay is still waiting to hear whether the change of a setting was saved, so no transfer was started."));
    await answer();
    assert.equal(starts(relay), 0, "nor later");
  });
}

const homesBox = (relay) => relay.find('input[aria-describedby^="connect-homes"]');

test("direct connections between homes have a box of their own, told by its own name", async () => {
  const relay = await openRelay();
  await relay.press("Settings");
  assert.match(homesBox(relay).closest("label").textContent, /Try direct connections between homes/);
  assert.ok(!homesBox(relay).checked);
  homesBox(relay).click();
  await settle();
  assert.deepEqual([relay.homes.on, homesBox(relay).checked, relay.lock.required], [true, true, false]);
  relay.refused.add("set_connect_homes");
  homesBox(relay).click();
  await settle();
  assert.ok(homesBox(relay).checked, "what holds, not what was clicked");
  await relay.press("Close");
  assert.ok(relay.has('The last change to "Try direct connections between homes" is not confirmed'));
  assert.ok(!lockBox(relay).warned());
});

for (const [command, startFiles] of [["start_send", sendFiles], ["start_receive", enterCode]]) {
  test(`${command} waits for a change of the setting for homes`, async () => {
    const relay = await openRelay();
    await relay.press("Settings");
    let answer;
    relay.late.set("set_connect_homes", new Promise((resolve) => (answer = resolve)));
    homesBox(relay).click();
    await relay.press("Close");
    await startFiles(relay);
    const starts = () => relay.calls.filter(([name]) => name === command).length;
    assert.equal(starts(), 0);
    answer();
    await settle();
    assert.equal(starts(), 1);
  });
}

const invited = (relay) => relay.has("Drop files to send");

/** Drags files over the window and drops them there. */
async function drop(relay, ...paths) {
  await relay.drag("enter", paths);
  await relay.drag("over");
  await relay.drag("drop", paths);
  assert.ok(!invited(relay));
}

test("a start sends the files that were there at the click, whatever comes while it waits", async () => {
  for (const chooser of ["Select Files", "Select Folder"]) {
    const relay = await openRelay();
    // A choice is still open when the start is pressed, and another one is dropped.
    let choose;
    const answer = await startDuringAChange(relay, async () => {
      await relay.press("Send");
      await drop(relay, "/pretend/first.jpg");
      relay.late.set("plugin:dialog|open", new Promise((resolve) => (choose = resolve)));
      await relay.press(chooser);
      await relay.press("Start Sending");
    });
    // Each of the two is refused, and that is said.
    const said = () => relay.has("The files of this transfer are fixed.");
    assert.ok(!said());
    const late = [() => drop(relay, "/pretend/second.jpg"), async () => (choose(), await settle())];
    if (chooser === "Select Folder") late.reverse();
    await late[0]();
    assert.ok(said());
    assert.match(relay.find('[role="status"]').textContent, /are fixed/);
    await late[1]();
    for (const button of relay.document.querySelectorAll("button")) {
      if (button.textContent.startsWith("Select")) assert.ok(button.disabled);
    }
    assert.ok(relay.has("first.jpg") && !relay.has("second.jpg") && !relay.has("one.jpg"));
    await answer();
    const [, sent] = relay.calls.find(([command]) => command === "start_send");
    assert.deepEqual([...sent.filePaths], ["/pretend/first.jpg"]);
    assert.equal(sent.signalServerUrl, "ws://localhost:8080");
    await relay.press("Cancel");
    await relay.press("Send");
    await drop(relay, "/pretend/third.jpg");
    assert.ok(!said() && relay.has("third.jpg"), "it went with the start");
  }
});

test("a picker that is still open when its screen is left adds nothing to the next one", async () => {
  for (const leave of [(relay) => relay.press("Back"), (relay) => relay.key("Escape")]) {
    const relay = await openRelay();
    await relay.press("Send");
    let choose;
    relay.late.set("plugin:dialog|open", new Promise((resolve) => (choose = resolve)));
    await relay.press("Select Files");
    await leave(relay);
    await relay.press("Send");
    await drop(relay, "/pretend/first.jpg");
    choose();
    await settle();
    assert.ok(relay.has("first.jpg") && !relay.has("one.jpg"));
  }
});

/** Leaves the screen and comes back to the very same one. */
const roundTrips = {
  async Settings(relay) {
    await relay.key(",", { metaKey: true, ctrlKey: true });
    await relay.key("Escape");
  },
  async "Send and Back"(relay) {
    await relay.press("Send");
    await relay.press("Back");
  },
  async "Back and Send"(relay) {
    await relay.press("Back");
    await relay.press("Send");
  },
  async "Back and another start"(relay) {
    relay.late.set("start_send", new Promise(() => {}));
    await relay.press("Back");
    await drop(relay, "/pretend/other.jpg");
    await relay.press("Start Sending");
    assert.ok(relay.has("Starting..."));
  },
};

for (const [what, begin, trips] of [
  ["a file picker of the first screen", (relay) => relay.key("o", { metaKey: true, ctrlKey: true }), ["Settings", "Send and Back"]],
  ["a paste on the first screen", (relay) => relay.key("v", { metaKey: true, ctrlKey: true }), ["Settings", "Send and Back"]],
  ["a file picker of the send screen", (relay) => relay.press("Select Files"), ["Settings", "Back and Send", "Back and another start"]],
  ["a folder picker of the send screen", (relay) => relay.press("Select Folder"), ["Settings", "Back and Send", "Back and another start"]],
]) {
  test(`${what} does not count after leaving and coming back`, async () => {
    for (const trip of trips) {
      const relay = await openRelay();
      let answer;
      const waits = new Promise((resolve) => (answer = resolve));
      relay.window.navigator.clipboard = { readText: () => waits.then(() => "8-cabin-crane") };
      relay.late.set("plugin:dialog|open", waits);
      const onSend = what.endsWith("send screen");
      if (onSend) await relay.press("Send");
      await begin(relay);
      await roundTrips[trip](relay);
      const before = relay.document.body.textContent;
      answer();
      await settle();
      assert.equal(relay.document.body.textContent, before, trip);
      assert.ok(relay.has(onSend ? "Choose individual files" : "Share files. No cloud."));
    }
  });
}

for (const [command, startFiles] of [["start_send", sendFiles], ["start_receive", enterCode]]) {
  test(`${command} is cancelled when its answer comes after leaving and coming back`, async () => {
    const relay = await openRelay();
    let answer;
    relay.late.set(command, new Promise((resolve) => (answer = resolve)));
    await startFiles(relay);
    await roundTrips.Settings(relay);
    const before = relay.document.body.textContent;
    answer();
    await settle();
    assert.equal(relay.document.body.textContent, before);
    assert.deepEqual(relay.calls.at(-1), ["cancel_transfer", { sessionId: "s1" }]);
  });
}

test("a picker or a paste from the first screen changes nothing behind open Settings", async () => {
  for (const key of ["o", "v"]) {
    const relay = await openRelay();
    let answer;
    const waits = new Promise((resolve) => (answer = resolve));
    relay.window.navigator.clipboard = { readText: () => waits.then(() => "8-cabin-crane") };
    relay.late.set("plugin:dialog|open", waits);
    await relay.key(key, { metaKey: true, ctrlKey: true });
    await relay.press("Settings");
    answer();
    await settle();
    await relay.press("Close");
    assert.ok(relay.has("Share files. No cloud."), key);
    // With Settings open these keys do nothing either.
    await relay.press("Settings");
    await relay.key(key, { metaKey: true, ctrlKey: true });
    await relay.press("Close");
    assert.ok(relay.has("Share files. No cloud."), key);
  }
});

test("receiving starts with the code, the folder and the server of the click", async () => {
  const relay = await openRelay();
  const answer = await startDuringAChange(relay, async () => {
    await relay.press("Receive");
    await relay.type(relay.find('input[placeholder^="Save to"]'), "/pretend/folder");
    await relay.type(relay.field(NUMBER), "7");
    await relay.type(relay.field(FIRST), "cabin");
    await relay.type(relay.field(SECOND), "crane");
    await relay.press("Connect");
  });
  await drop(relay, "/pretend/second.jpg");
  await answer();
  const [, asked] = relay.calls.find(([command]) => command === "start_receive");
  assert.deepEqual({ ...asked }, {
    code: "7-cabin-crane", saveDir: "/pretend/folder", signalServerUrl: "ws://localhost:8080",
  });
});

const receives = (relay) => relay.calls.filter(([command]) => command === "start_receive").map(([, args]) => args.saveDir);
const picks = (relay) => relay.calls.filter(([command]) => command === "plugin:dialog|open").map(([, args]) => args.options);

test("without a folder Relay asks for one before it connects, and only once", async () => {
  const relay = await openRelay({ folder: "" });
  relay.answers["plugin:dialog|open"] = null;
  await enterCode(relay);
  assert.deepEqual(receives(relay), [], "no answer, no start");
  assert.equal(relay.field(NUMBER).value, "7", "the code stays");
  relay.answers["plugin:dialog|open"] = "/pretend/picked ";
  await relay.press("Connect");
  assert.deepEqual(receives(relay), ["/pretend/picked "]);
  assert.ok(relay.has("Connecting to sender..."));
  assert.deepEqual(picks(relay).map((options) => [options.directory, options.multiple]), [[true, false], [true, false]]);
  await relay.press("Cancel");
  await enterCode(relay);
  assert.deepEqual(receives(relay), ["/pretend/picked ", "/pretend/picked "], "as it was picked, the space too");
  assert.equal(picks(relay).length, 2, "not asked again");
  await relay.press("Cancel");
  await relay.press("Settings");
  assert.equal(relay.find("#setting-save-dir").value, "/pretend/picked ");
});

test("a folder picked after the screen was left starts nothing and is not kept", async () => {
  for (const leave of [(relay) => relay.press("Back"), (relay) => relay.key("Escape")]) {
    const relay = await openRelay({ folder: "" });
    relay.answers["plugin:dialog|open"] = "/pretend/picked";
    let choose;
    relay.late.set("plugin:dialog|open", new Promise((resolve) => (choose = resolve)));
    await enterCode(relay);
    await relay.press("Connect");
    assert.equal(picks(relay).length, 1, "one question at a time");
    await leave(relay);
    await relay.press("Receive");
    choose();
    await settle();
    assert.deepEqual(receives(relay), []);
    assert.equal(relay.window.localStorage.getItem("relay:defaultSaveDir"), null);
    assert.ok(relay.field(NUMBER), "the new screen stays");
  }
});

test("a folder question that fails says so", async () => {
  const relay = await openRelay({ folder: "" });
  relay.refused.add("plugin:dialog|open");
  await enterCode(relay);
  assert.deepEqual(receives(relay), []);
  assert.ok(relay.has("plugin:dialog|open refused"));
});

test("Settings opened while a start waits end that start, and the next one works", async () => {
  const relay = await openRelay();
  const answer = await startDuringAChange(relay, sendFiles);
  await relay.key(",", { metaKey: true, ctrlKey: true });
  await relay.type(relay.find("#setting-signal-url"), "ws://another");
  await answer();
  await relay.key("Escape");
  assert.ok(!relay.calls.some(([command]) => command === "start_send"));
  await relay.press("Start Sending");
  assert.equal(relay.calls.find(([command]) => command === "start_send")[1].signalServerUrl, "ws://another");
});

test("a picker or a paste from the first screen does not reach a start that came after it", async () => {
  const relay = await openRelay();
  let choose;
  let paste;
  relay.window.navigator.clipboard = { readText: () => new Promise((resolve) => (paste = resolve)) };
  relay.late.set("plugin:dialog|open", new Promise((resolve) => (choose = resolve)));
  await relay.key("o", { metaKey: true, ctrlKey: true });
  await relay.key("v", { metaKey: true, ctrlKey: true });
  const answer = await startDuringAChange(relay, async () => {
    await relay.press("Send");
    await drop(relay, "/pretend/first.jpg");
    await relay.press("Start Sending");
  });
  choose();
  paste("8-cabin-crane");
  await settle();
  assert.ok(relay.has("first.jpg") && !relay.has("one.jpg"));
  await answer();
  assert.ok(relay.has("Waiting for receiver..."));
});

test("Settings opened again show what was asked for while a change waits", async () => {
  const relay = await openRelay();
  for (const [from, to] of [["off", "on"], ["on", "off"]]) {
    await relay.press("Settings");
    const box = lockBox(relay);
    assert.equal(box.state(), from);
    let answer;
    relay.late.set("set_require_post_quantum", new Promise((resolve) => (answer = resolve)));
    await box.click();
    await relay.press("Close");
    await relay.press("Settings");
    assert.equal(box.state(), to);
    answer();
    await settle();
    assert.equal(box.state(), to);
    await relay.press("Close");
  }
});

test("the focus stays on the warning's button when another screen comes up", async () => {
  const relay = await openRelay();
  let answer;
  relay.late.set("start_receive", new Promise((resolve) => (answer = resolve)));
  relay.refused.add("cancel_transfer");
  await enterCode(relay);
  await relay.key("Escape");
  answer();
  await triedThrice();
  relay.answers.start_receive = "s2";
  await enterCode(relay);
  const again = [...relay.document.querySelectorAll("button")].find((b) => b.textContent.trim() === "Try again");
  again.focus();
  await relay.emit("fileOffer", { ...FILES, session_id: "s2" });
  assert.ok(relay.has("Incoming Files"));
  assert.equal(relay.document.activeElement, again);
});

test("keys of an input method do nothing to the suggestions", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  const field = relay.document.querySelector('[role="combobox"]');
  await relay.type(field, "c");
  await relay.key("ArrowDown", { isComposing: true });
  assert.equal(field.getAttribute("aria-activedescendant"), null);
  await relay.key("ArrowDown");
  assert.ok(field.getAttribute("aria-activedescendant"));
  await relay.key("Enter", { isComposing: true });
  assert.equal(field.value, "c");
  // WebKit reports the key that ends the word afterwards, with this key code only.
  await relay.key("Enter", { keyCode: 229 });
  assert.equal(field.value, "c");
});

test("Escape that ends a word of an input method leaves Settings open", async () => {
  const relay = await openRelay();
  await relay.press("Settings");
  relay.find("#setting-signal-url").focus();
  for (const more of [{ keyCode: 229 }, { isComposing: true }]) await relay.key("Escape", more);
  assert.ok(relay.find("#setting-signal-url"));
});

test("the number field takes full-width digits, and waits for the input method", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  const field = relay.field(NUMBER);
  await relay.type(field, "\uff17");
  assert.equal(field.value, "7");
  field.value = "\uff17\uff12";
  field.dispatchEvent(new relay.window.InputEvent("input", { bubbles: true, isComposing: true }));
  assert.equal(field.value, "\uff17\uff12", "untouched while it is put together");
  field.dispatchEvent(new relay.window.CompositionEvent("compositionend", { bubbles: true }));
  assert.equal(field.value, "72");
  for (const dash of ["\uff0d", "\u30fc", "\u2212"]) {
    await relay.type(field, `\uff17\uff12${dash}`);
    assert.equal(field.value, "72");
    assert.equal(relay.focused(), FIRST);
  }
});

test("Enter in the second word field connects", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  await relay.type(relay.field(NUMBER), "7");
  await relay.type(relay.field(FIRST), "cabin");
  await relay.type(relay.field(SECOND), "crane");
  await relay.key("Enter");
  const start = relay.calls.find(([command]) => command === "start_receive");
  assert.equal(start?.[1].code, "7-cabin-crane");
});

test("pressing the mouse on a suggestion leaves the focus in the field", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  await relay.type(relay.field(FIRST), "ca");
  const down = new relay.window.MouseEvent("mousedown", { bubbles: true, cancelable: true });
  relay.options()[0].dispatchEvent(down);
  assert.equal(down.defaultPrevented, true);
});

test("the status line names the lock on the offer and on the finished screen", async () => {
  const relay = await openRelay();
  const line = () => relay.find('[role="status"]')?.textContent ?? "";
  await enterCode(relay);
  await relay.emit("connectionTypeChanged", { connection_type: "direct", lock: "post_quantum" });
  await relay.emit("fileOffer", FILES);
  assert.match(line(), /Direct, post-quantum lock/);
  await relay.press("Accept");
  await relay.emit("transferComplete", { file_count: 2, total_bytes: 100, duration_seconds: 1, average_speed: 100 });
  assert.equal(relay.focused(), "Transfer Complete");
  assert.match(line(), /Direct, post-quantum lock/);
});

test("an offer that is accepted after a failed Decline is not one to stop", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("fileOffer", FILES);
  relay.refused.add("accept_transfer").add("cancel_transfer");
  await relay.press("Decline");
  assert.ok(relay.has("may still be running"));
  relay.refused.clear();
  await relay.press("Accept");
  assert.deepEqual(relay.calls.at(-1), ["accept_transfer", { sessionId: "s1", accept: true }]);
  assert.ok(!relay.has("may still be running"));
  // If it cannot be stopped later, that is told as before.
  relay.refused.add("cancel_transfer");
  await relay.emit("transferProgress", progressAt(10));
  await relay.press("Cancel");
  assert.ok(relay.has("may still be running"));
});

test("a transfer that comes onto the list during Try again has not been tried", async () => {
  const relay = await openRelay();
  let abandoned;
  relay.late.set("start_receive", new Promise((resolve) => (abandoned = resolve)));
  relay.refused.add("cancel_transfer");
  await enterCode(relay);
  await relay.key("Escape");
  relay.answers.start_send = { code: "8-cabin-crane", session_id: "s2", port: 5000 };
  for (const name of ["Send", "Select Files", "Start Sending"]) await relay.press(name);
  abandoned();
  await triedThrice();
  // The first one is tried again and will be stopped. Meanwhile the second cannot be.
  let answer;
  relay.refused.clear();
  relay.late.set("cancel_transfer", new Promise((resolve) => (answer = resolve)));
  await relay.press("Try again");
  relay.late.clear();
  relay.refused.add("cancel_transfer");
  await relay.press("Cancel");
  relay.refused.clear();
  answer();
  await settle();
  assert.ok(relay.has("A transfer could not be stopped") && relay.has("Try again"));
  assert.ok(!relay.has("That did not work."));
});

test("an offer that is accepted during Try again is not stopped", async () => {
  const relay = await openRelay();
  let answer;
  relay.late.set("start_receive", new Promise((resolve) => (answer = resolve)));
  relay.refused.add("accept_transfer").add("cancel_transfer");
  await enterCode(relay);
  await relay.key("Escape");
  answer();
  await triedThrice();
  relay.answers.start_receive = "s2";
  await enterCode(relay);
  await relay.emit("fileOffer", { ...FILES, session_id: "s2" });
  await relay.press("Decline");
  // Both are on the list. The first one takes its time, and the second is accepted.
  relay.refused.clear();
  relay.late.set("cancel_transfer", new Promise((resolve) => (answer = resolve)));
  relay.calls.length = 0;
  await relay.press("Try again");
  await relay.press("Accept");
  answer();
  await settle();
  assert.deepEqual(relay.calls, [
    ["cancel_transfer", { sessionId: "s1" }],
    ["accept_transfer", { sessionId: "s2", accept: true }],
  ]);
  assert.ok(relay.has("Incoming Files") && !relay.has("may still be running"));
});

test("an ordinary Accept does not move the focus", async () => {
  const relay = await openRelay();
  await enterCode(relay);
  await relay.emit("fileOffer", FILES);
  relay.document.activeElement.blur();
  // WebKit gives a button no focus when it is clicked.
  [...relay.document.querySelectorAll("button")].find((b) => b.textContent.trim() === "Accept").click();
  await settle();
  assert.equal(relay.calls.at(-1)[0], "accept_transfer");
  assert.equal(relay.focused(), null);
});

test("a held Enter takes the word and does not connect with it", async () => {
  const relay = await openRelay();
  await relay.press("Receive");
  await relay.type(relay.field(NUMBER), "7");
  await relay.type(relay.field(FIRST), "cabin");
  await relay.type(relay.field(SECOND), "cran");
  await relay.key("ArrowDown");
  await relay.key("Enter");
  assert.equal(relay.field(SECOND).value, "crane");
  await relay.key("Enter", { repeat: true });
  assert.ok(!relay.calls.some(([command]) => command === "start_receive"));
  await relay.key("Enter");
  assert.ok(relay.calls.some(([command]) => command === "start_receive"));
});

test("the chosen suggestion is scrolled into view", async () => {
  const relay = await openRelay();
  const shown = [];
  relay.window.Element.prototype.scrollIntoView = function ({ block }) {
    shown.push([this.textContent, block]);
  };
  await relay.press("Receive");
  await relay.type(relay.field(FIRST), "ca");
  await relay.key("ArrowDown");
  assert.deepEqual(shown, [[relay.options()[0].textContent, "nearest"]]);
});

test("when a title gets the focus, what belongs to it is there already", async () => {
  const relay = await openRelay();
  const seen = [];
  relay.document.addEventListener("focusin", (event) => {
    const title = event.target.textContent.trim();
    if (title === "Incoming Files") seen.push(relay.find("#offer-summary").textContent);
    if (title === "Transfer Failed") seen.push(relay.find('[role="alert"]').textContent);
  });
  await enterCode(relay);
  await relay.emit("fileOffer", FILES);
  await relay.emit("error", { message: "it broke" });
  await relay.press("Try Again");
  // The same for a start that is refused.
  relay.refused.add("start_receive").add("start_send");
  await enterCode(relay);
  await relay.press("Try Again");
  for (const name of ["Send", "Select Files", "Start Sending"]) await relay.press(name);
  assert.deepEqual(seen, [
    "2 file(s), 2.0 KB",
    "Transfer Failedit broke",
    "Transfer FailedError: start_receive refused",
    "Transfer FailedError: start_send refused",
  ]);
});

test("while a start waits, its button keeps the focus, says so, and starts nothing more", async () => {
  const relay = await openRelay();
  let answer;
  relay.late.set("start_send", new Promise((resolve) => (answer = resolve)));
  await sendFiles(relay);
  assert.equal(relay.focused(), "Starting...");
  assert.equal(relay.document.activeElement.getAttribute("aria-disabled"), "true");
  assert.equal(relay.find('[role="status"]').textContent, "Starting...");
  await relay.press("Starting...");
  answer();
  await settle();
  assert.equal(relay.calls.filter(([command]) => command === "start_send").length, 1);
  assert.equal(relay.focused(), "Transfer Code");
});

test("a lock change that is refused leaves the box unknown until the window has heard what holds", async () => {
  const relay = await openRelay();
  await relay.press("Settings");
  const box = lockBox(relay);
  let answer;
  relay.late.set("get_require_post_quantum", new Promise((resolve) => (answer = resolve)));
  relay.refused.add("set_require_post_quantum");
  await box.click();
  assert.equal(box.state(), "unknown, locked");
  assert.match(relay.find('[role="alert"]').textContent, /answered with an error/);
  await box.click();
  assert.equal(box.state(), "unknown, locked");
  assert.equal(relay.calls.filter(([command]) => command === "set_require_post_quantum").length, 1);
  answer();
  await settle();
  assert.equal(box.state(), "off");
  assert.ok(relay.find('[role="alert"]'), "the error stays");
});

test("dropped files and folders are taken as they come, and the window invites them", async () => {
  const relay = await openRelay();
  await relay.drag("enter", ["/pretend/a.jpg"]);
  assert.ok(invited(relay));
  await relay.drag("leave");
  assert.ok(!invited(relay) && relay.has("Share files. No cloud."));
  await drop(relay, "/pretend/a.jpg", "/pretend/b.jpg", "/pretend/a folder");
  assert.ok(relay.has("Send Files"));
  // On the send screen the new ones replace the old ones.
  await drop(relay, "/pretend/c.jpg", "/pretend/a folder");
  assert.ok(!relay.has("a.jpg"));
  await relay.press("Start Sending");
  const [, sent] = relay.calls.find(([command]) => command === "start_send");
  assert.deepEqual([...sent.filePaths], ["/pretend/c.jpg", "/pretend/a folder"]);
  // The code waits now.
  await relay.drag("enter", ["/pretend/d.jpg"]);
  assert.ok(!invited(relay));
  await relay.drag("drop", ["/pretend/d.jpg"]);
  assert.ok(relay.has("Waiting for receiver..."));
});

test("a dragged text or web link does nothing", async () => {
  const relay = await openRelay();
  for (const paths of [[], ["https://example.com/a.jpg"], ["http://example.com/"]]) {
    for (const type of ["enter", "over", "drop"]) {
      await relay.drag(type, type === "over" ? undefined : paths);
      assert.ok(!invited(relay) && relay.has("Share files. No cloud."), `${type} ${paths}`);
    }
  }
});

test("a file that is dragged over a start is refused with a word, a dragged text is not", async () => {
  const relay = await openRelay();
  relay.late.set("start_send", new Promise(() => {}));
  const said = () => relay.has("The files of this transfer are fixed.");
  for (const name of ["Send", "Select Files"]) await relay.press(name);
  // The drag was there before the start.
  await relay.drag("enter", ["/pretend/late.jpg"]);
  assert.ok(invited(relay));
  await relay.press("Start Sending");
  assert.ok(!invited(relay) && !said());
  await relay.drag("over");
  assert.ok(said());
  const line = relay.find('[role="status"]').lastChild;
  await relay.drag("over");
  await relay.drag("drop", ["/pretend/late.jpg"]);
  assert.equal(relay.find('[role="status"]').lastChild, line, "said once");
  assert.ok(!relay.has("late.jpg"));

  const other = await openRelay();
  other.late.set("start_send", new Promise(() => {}));
  await sendFiles(other);
  for (const type of ["enter", "over", "drop"]) await other.drag(type, type === "over" ? undefined : []);
  assert.ok(!other.has("The files of this transfer are fixed."));
});

test("a drop while Settings are open changes no files behind them", async () => {
  const relay = await openRelay();
  await relay.press("Send");
  await drop(relay, "/pretend/first.jpg");
  await relay.key(",", { metaKey: true, ctrlKey: true });
  await relay.drag("enter", ["/pretend/second.jpg"]);
  assert.ok(!invited(relay));
  await relay.drag("drop", ["/pretend/second.jpg"]);
  await relay.key("Escape");
  assert.ok(relay.has("first.jpg") && !relay.has("second.jpg"));
});

test("a start waits with the server and the folder of the click, also when both change", async () => {
  for (const command of ["start_send", "start_receive"]) {
    const relay = await openRelay();
    const fields = [];
    /** Keeps a field that leaves the screen, so that it can still change its value later. */
    const keep = (selector) => fields.push(relay.find(selector));
    await relay.press("Settings");
    keep("#setting-signal-url");
    await relay.press("Close");
    const answer = await startDuringAChange(relay, async () => {
      if (command === "start_send") return sendFiles(relay);
      await relay.press("Receive");
      keep('input[placeholder^="Save to"]');
      await relay.type(fields[1], "/pretend/folder");
      keep(`input[aria-label="${NUMBER}"]`);
      await relay.type(fields[2], "7");
      await relay.type(relay.field(FIRST), "cabin");
      await relay.type(relay.field(SECOND), "crane");
      await relay.press("Connect");
    });
    for (const [i, value] of ["ws://another", "/another/folder", "8"].slice(0, fields.length).entries()) {
      relay.document.body.append(fields[i]);
      await relay.type(fields[i], value);
    }
    await answer();
    const [, asked] = relay.calls.find(([name]) => name === command);
    assert.equal(asked.signalServerUrl, "ws://localhost:8080");
    if (command === "start_receive") {
      assert.deepEqual([asked.code, asked.saveDir], ["7-cabin-crane", "/pretend/folder"]);
    }
    fields.forEach((field) => field.remove());
    await relay.press("Cancel");
    await relay.press("Settings");
    assert.equal(relay.find("#setting-signal-url").value, "ws://another", "the change did arrive");
  }
});
