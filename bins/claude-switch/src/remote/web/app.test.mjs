// The phone page, run with a stand-in document, clock and server. `cargo test` runs this file
// (`remote::tests::the_phone_page_passes_its_own_tests`); alone: `node --test app.test.mjs`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const here = name => readFileSync(new URL(name, import.meta.url), "utf8");
const script = new vm.Script(here("./app.js"), { filename: "app.js" });
const html = here("./index.html");
const HEIGHT = 100;

class Element {
  constructor(tag) {
    Object.assign(this, { tag, nodes: [], dataset: {}, hidden: false, parentNode: null, own: "", heard: {} });
  }
  get textContent() { return this.own + this.nodes.map(node => node.textContent).join(""); }
  set textContent(text) { this.replaceChildren(); this.own = text; }
  get children() { return this.nodes.filter(node => node.tag !== "#text"); }
  get firstElementChild() { return this.children[0] ?? null; }
  get nextElementSibling() {
    const all = this.parentNode.children;
    return all[all.indexOf(this) + 1] ?? null;
  }
  append(...nodes) { for (const node of nodes) this.insertBefore(node, null); }
  prepend(...nodes) {
    const first = this.nodes[0] ?? null;
    for (const node of nodes) this.insertBefore(node, first);
  }
  insertBefore(node, next) {
    node.remove();
    this.nodes.splice(next === null ? this.nodes.length : this.nodes.indexOf(next), 0, node);
    node.parentNode = this;
  }
  replaceChildren(...nodes) {
    for (const node of [...this.nodes]) node.remove();
    this.append(...nodes);
  }
  remove() {
    if (!this.parentNode) return;
    this.parentNode.nodes.splice(this.parentNode.nodes.indexOf(this), 1);
    this.parentNode = null;
  }
  querySelectorAll(tag) {
    return this.children.flatMap(node => [...(node.tag === tag ? [node] : []), ...node.querySelectorAll(tag)]);
  }
  addEventListener(name, run) { (this.heard[name] ??= []).push(run); }
  fire(name, event = {}) { for (const run of this.heard[name] ?? []) run(event); }
  click() { assert(!this.hidden && !this.disabled, "a button that can be pressed"); this.fire("click"); }
  focus() {}
}

/** The page in a phone, with a server whose tabs and messages a test changes. */
class Phone {
  now = 0;
  timers = [];
  requests = [];
  streams = [];
  scrolls = [];
  reloads = 0;
  server = { run: "run1", state: "up", tabs: new Map() };

  /** With another phone: the same one after a reload of the page. */
  constructor(before) {
    const phone = this;
    if (before) this.server = before.server;
    const body = new Element("body");
    this.byId = {};
    const open = [body];
    for (const [, close, tag, attributes] of html.matchAll(/<(\/?)(\w+)([^>]*)>/g)) {
      if (close) { if (open.length > 1) open.pop(); continue; }
      const node = new Element(tag);
      node.hidden = /\shidden\b/.test(attributes);
      const id = /\sid="(\w+)"/.exec(attributes)?.[1];
      if (id) this.byId[id] = node;
      open.at(-1).append(node);
      if (!["meta", "link"].includes(tag)) open.push(node);
    }
    this.document = Object.assign(new Element("#document"), {
      hidden: false,
      activeElement: body,
      querySelector: id => this.byId[id.slice(1)] ?? null,
      createElement: tag => {
        const node = new Element(tag);
        node.getBoundingClientRect = () => {
          const top = this.articles().indexOf(node) * HEIGHT - this.window.scrollY;
          return { top, bottom: top + HEIGHT };
        };
        return node;
      },
      createTextNode: text => Object.assign(new Element("#text"), { own: text }),
      documentElement: { get scrollHeight() { return phone.articles().length * HEIGHT; } },
    });
    this.window = Object.assign(new Element("#window"), {
      scrollY: 0,
      innerHeight: 600,
      scrollTo: (_, y) => {
        this.window.scrollY = Math.max(0, Math.min(y, this.document.documentElement.scrollHeight - 600));
        this.scrolls.push(this.window.scrollY);
      },
    });
    this.history = {
      entries: before?.history.entries ?? [null],
      at: before?.history.at ?? 0,
      get state() { return this.entries[this.at]; },
      pushState(state) { this.entries.splice(++this.at, Infinity, structuredClone(state)); },
      replaceState(state) { this.entries[this.at] = structuredClone(state); },
      go(by) {
        setImmediate(() => { this.at += by; phone.window.fire("popstate", { state: this.state }); });
      },
      back() { this.go(-1); },
    };
    class EventSource extends Element {
      static CLOSED = 2;
      constructor(url) {
        super("#stream");
        Object.assign(this, { url, readyState: 0 });
        phone.streams.push(this);
        setImmediate(() => {
          if (this.readyState === 2) return;
          const up = phone.server.state === "up";
          this.readyState = up ? 1 : 2;
          if (up) this.onopen?.(); else this.onerror?.();
        });
      }
      close() { this.readyState = 2; }
    }
    script.runInContext(vm.createContext({
      document: this.document,
      window: this.window,
      history: this.history,
      location: { reload: () => { this.reloads += 1; } },
      EventSource,
      AbortController,
      fetch: (path, options) => this.answer(path, options),
      Date: { now: () => this.now },
      setTimeout: (run, wait) => { this.timers.push({ run, at: this.now + wait }); return this.timers.at(-1); },
      clearTimeout: timer => { this.timers = this.timers.filter(one => one !== timer); },
    }));
  }

  /** What Cloudflare and Switch answer. */
  async answer(path, { headers = {}, redirect, signal } = {}) {
    const request = { path, at: this.now };
    this.requests.push(request);
    const reply = (status, body = "", tag = null) => {
      request.status = status;
      return {
        status,
        ok: status >= 200 && status < 300,
        type: "basic",
        headers: { get: name => (name.toLowerCase() === "etag" ? tag : null) },
        json: async () => JSON.parse(body),
      };
    };
    const { state, run, tabs } = this.server;
    if (state === "down") return reply(502);
    const never = () => new Promise((_, fail) => signal?.addEventListener("abort", () => fail(new Error("aborted"))));
    if (state === "stuck") return never();
    if (state === "stuck half way") return { ...reply(200), json: never };
    if (state === "signed out") {
      if (headers["X-Requested-With"] === "XMLHttpRequest") return reply(401);
      if (redirect === "manual") return { ...reply(0), type: "opaqueredirect" };
      throw new TypeError("Failed to fetch");
    }
    let body;
    const [, id, before] = /^\/tabs\/(\d+)(?:\?before=(.*))?$/.exec(path) ?? [];
    if (id === undefined) {
      const rows = Array.from(tabs, ([id, tab]) => ({
        id, title: tab.title, folder: "", model: "", state: "Running", activity: "",
      }));
      body = JSON.stringify({ server: run, tabs: rows });
    } else {
      const tab = tabs.get(id);
      if (!tab) return reply(404);
      const end = before ? tab.items.findIndex(item => item.key === before) : tab.items.length;
      const start = Math.max(0, end - 100);
      body = JSON.stringify({
        generation: `${run}:${tab.generation ?? 1}`,
        mask: 0,
        waiting: tab.items.filter(item => item.pending).map(item => item.key),
        earlier: start ? tab.items[start].key : null,
        items: tab.items.slice(start, end),
      });
    }
    if (before) await this.held;
    const tag = `"${createHash("sha1").update(body).digest("hex")}"`;
    return headers["If-None-Match"] === tag ? reply(304, "", tag) : reply(200, body, tag);
  }

  /** The tab's messages are numbered from 1. */
  open(id, count, title = `Chat ${id}`) {
    this.server.tabs.set(id, { title, items: [] });
    this.say(id, count);
  }
  say(id, count) {
    const { items } = this.server.tabs.get(id);
    for (let n = 0; n < count; n += 1) items.push(item(items.length + 1));
  }
  /** Switch says that something changed. */
  update() { this.streams.at(-1).fire("update"); }

  articles() { return this.byId.chat.hidden ? [] : this.byId.chat.querySelectorAll("article"); }
  shown() { return this.articles().map(node => Number(node.dataset.key.split(".")[0])); }
  rows() { return this.byId.tabs.hidden ? [] : this.byId.tabs.children.map(node => node.dataset.tab).filter(Boolean); }
  status() { return this.byId.status.textContent; }
  tap(id) { this.byId.tabs.children.find(node => node.dataset.tab === id).click(); }

  async settle() { for (let n = 0; n < 12; n += 1) await new Promise(setImmediate); }
  async pass(ms) {
    const until = this.now + ms;
    await this.settle();
    for (;;) {
      const next = this.timers.filter(timer => timer.at <= until).sort((a, b) => a.at - b.at)[0];
      if (!next) break;
      this.timers = this.timers.filter(timer => timer !== next);
      this.now = Math.max(this.now, next.at);
      next.run();
      await this.settle();
    }
    this.now = until;
  }
}

const item = (n, text = `Message ${n}`, label = "Assistant") =>
  ({ key: `${n}.0.0`, label, tokens: [{ kind: "text", value: text }] });
const range = (from, to) => Array.from({ length: to - from + 1 }, (_, n) => from + n);

/** A phone with the chat of tab 1 open. */
async function reading(count) {
  const phone = new Phone();
  phone.open("1", count);
  phone.open("2", 3);
  // The page's first read finds no tabs yet.
  await phone.pass(2000);
  phone.tap("1");
  await phone.pass(2000);
  return phone;
}

test("the live stream is opened again after Switch was away", async () => {
  const phone = await reading(5);
  phone.server.state = "down";
  // Any answer but a stream ends an EventSource for good.
  phone.streams.at(-1).readyState = 2;
  phone.streams.at(-1).onerror();
  await phone.pass(4000);
  assert.match(phone.status(), /interrupted|Reconnecting/);
  const before = phone.streams.length;
  phone.server.state = "up";
  await phone.pass(10_000);
  assert(phone.streams.length > before && phone.streams.at(-1).readyState !== 2);
  assert.equal(phone.streams.filter(stream => stream.readyState !== 2).length, 1);
  assert.equal(phone.status(), "");
  phone.say("1", 38);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 43));
});

test("a stream the browser reopens by itself is left alone", async () => {
  const phone = await reading(5);
  const streams = phone.streams.length;
  phone.streams.at(-1).readyState = 0;
  phone.streams.at(-1).onerror();
  await phone.pass(10_000);
  assert.equal(phone.streams.length, streams);
});

test("an ended sign-in clears the page and asks for a new one", async () => {
  const phone = await reading(5);
  phone.server.state = "signed out";
  phone.streams.at(-1).readyState = 2;
  phone.streams.at(-1).onerror();
  await phone.pass(4000);
  assert.deepEqual([phone.shown(), phone.rows()], [[], []]);
  assert(!phone.byId.title.textContent.includes("Chat 1"));
  assert.match(phone.status(), /sign-in has ended/);
  const asked = phone.requests.length;
  phone.window.fire("online");
  await phone.pass(60_000);
  assert.equal(phone.requests.length, asked, "nothing is tried again and again");
  phone.byId.signin.click();
  assert.equal(phone.reloads, 1);
});

test("a read that never ends is given up", async () => {
  for (const [state, wait] of [["stuck", 40_000], ["stuck half way", 130_000]]) {
    const phone = await reading(5);
    phone.server.state = state;
    phone.update();
    await phone.pass(5000);
    phone.server.state = "up";
    phone.say("1", 3);
    phone.update();
    await phone.pass(wait);
    assert.deepEqual(phone.shown(), range(1, 8), state);
    assert.equal(phone.status(), "");
  }
});

test("a stream that went silent is opened again", async () => {
  const phone = await reading(5);
  const streams = phone.streams.length;
  for (let n = 0; n < 6; n += 1) {
    await phone.pass(20_000);
    phone.streams.at(-1).fire("heartbeat");
  }
  assert.equal(phone.streams.length, streams, "the server is still there");
  phone.say("1", 2);
  await phone.pass(55_000);
  assert.equal(phone.streams.length, streams + 1);
  assert.deepEqual(phone.shown(), range(1, 7));
});

test("the result of a call that left the newest page is read again", async () => {
  const phone = await reading(4);
  const { items } = phone.server.tabs.get("1");
  items.push({ ...item(5, "Bash", "Tool"), pending: true });
  phone.say("1", 3);
  phone.update();
  await phone.pass(2000);
  phone.say("1", 98);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 106), "it still runs, so nothing is missing");
  items[4] = item(5, "Bash with its result", "Tool");
  phone.say("1", 1);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(6, 107));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(1, 107));
  assert.match(phone.articles()[4].textContent, /with its result/);
});

test("notices beside each other all stay when the page moves on", async () => {
  const phone = await reading(5);
  // As `snapshot.rs` numbers them: from half of the largest usize.
  for (const block of ["9223372036854775807", "9223372036854775808"]) {
    phone.server.tabs.get("1").items.push({ ...item(5, block, "Notice"), key: `5.${block}.0` });
  }
  phone.update();
  await phone.pass(2000);
  // The newest hundred now begin with the second notice.
  phone.say("1", 99);
  phone.update();
  await phone.pass(2000);
  assert.equal(phone.articles().length, 106);
});

test("a tool that finishes while Earlier is on its way is not shown as running", async () => {
  const phone = await reading(150);
  const { items } = phone.server.tabs.get("1");
  items[4] = { ...item(5, "Bash", "Tool"), pending: true };
  phone.update();
  await phone.pass(2000);
  let arrive;
  phone.held = new Promise(done => { arrive = done; });
  phone.byId.earlier.click();
  await phone.settle();
  items[4] = item(5, "Bash with its result", "Tool");
  phone.update();
  await phone.pass(2000);
  arrive();
  await phone.settle();
  assert.deepEqual(phone.shown(), range(6, 150), "nothing from before the result");
  phone.byId.earlier.click();
  await phone.settle();
  assert.deepEqual(phone.shown(), range(1, 150));
  assert(phone.articles()[4].textContent.includes("Bash with its result"));
  assert(phone.byId.earlier.hidden);
});

test("new messages leave no gap after Earlier", async () => {
  const phone = await reading(202);
  assert.deepEqual(phone.shown(), range(103, 202));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(3, 202));
  phone.say("1", 10);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(3, 212));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(1, 212));
  assert(phone.byId.earlier.hidden);
});

test("a message being read stays where it is", async () => {
  const phone = await reading(150);
  phone.window.scrollTo(0, 250);
  phone.say("1", 10);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(51, 160));
  assert.equal(phone.window.scrollY, 250);
});

test("after more than a page of new messages Earlier loads what was missed", async () => {
  const phone = await reading(202);
  phone.byId.earlier.click();
  await phone.pass(100);
  phone.say("1", 150);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(253, 352));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(153, 352));
});

test("a streaming tab is read once a second at most", async () => {
  const phone = await reading(5);
  phone.requests.length = 0;
  for (let n = 0; n < 50; n += 1) {
    phone.say("1", 1);
    phone.update();
    await phone.pass(100);
  }
  assert(phone.requests.filter(request => request.path === "/tabs").length <= 6);
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 55), "the last change is read too");
});

test("another tab's change downloads and redraws nothing in the open chat", async () => {
  const phone = await reading(20);
  const nodes = phone.articles();
  phone.requests.length = 0;
  phone.scrolls.length = 0;
  phone.server.tabs.get("2").title = "Still going";
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.requests.map(({ path, status }) => [path, status]), [["/tabs", 200], ["/tabs/1", 304]]);
  assert(phone.articles().every((node, n) => node === nodes[n]));
  assert.deepEqual(phone.scrolls, []);
});

test("only the message that grows is drawn again, and the page does not move", async () => {
  const phone = await reading(20);
  phone.window.scrollTo(0, 300);
  phone.scrolls.length = 0;
  const nodes = phone.articles();
  phone.server.tabs.get("1").items[19] = item(20, "Message 20 goes on");
  phone.update();
  await phone.pass(2000);
  const now = phone.articles();
  assert.equal(now.length, 20);
  assert(now.slice(0, 19).every((node, n) => node === nodes[n]));
  assert.match(now[19].textContent, /goes on/);
  assert.deepEqual(phone.scrolls, []);
});

test("a tab list that changed behind an open chat is drawn on the way back", async () => {
  const phone = await reading(5);
  phone.open("3", 1);
  phone.update();
  phone.byId.back.click();
  await phone.pass(3000);
  assert.deepEqual(phone.rows(), ["1", "2", "3"]);
});

test("the phone's Back button returns to the list, and Forward to the chat", async () => {
  const phone = await reading(5);
  assert.equal(phone.history.at, 1);
  phone.history.back();
  await phone.pass(100);
  assert.deepEqual([phone.rows(), phone.shown()], [["1", "2"], []]);
  phone.history.go(1);
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(1, 5));
  phone.byId.back.click();
  await phone.pass(100);
  assert.equal(phone.history.at, 0, "the page's own button adds no step");
  assert.deepEqual(phone.rows(), ["1", "2"]);
});

test("signing in again returns to the chat", async () => {
  const phone = new Phone(await reading(5));
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 5));
  phone.history.back();
  await phone.pass(100);
  assert.deepEqual(phone.rows(), ["1", "2"]);
});

test("a tab closed on the PC says so in the list", async () => {
  const phone = await reading(5);
  phone.server.tabs.delete("1");
  phone.update();
  await phone.pass(5000);
  assert.deepEqual([phone.rows(), phone.shown(), phone.history.at], [["2"], [], 0]);
  assert.match(phone.status(), /closed or handed over/);
  phone.tap("2");
  await phone.pass(100);
  assert.equal(phone.status(), "");
});

test("after a restart of Switch the same tab number is not taken for the same chat", async () => {
  const phone = await reading(5);
  phone.server.run = "run2";
  phone.server.tabs.get("1").title = "Another chat";
  phone.update();
  await phone.pass(5000);
  assert.deepEqual([phone.rows(), phone.shown(), phone.history.at], [["1", "2"], [], 0]);
  assert.match(phone.status(), /restarted/);
  // Forward would open the number of the old run.
  phone.history.go(1);
  await phone.pass(2000);
  assert.deepEqual([phone.rows(), phone.shown()], [["1", "2"], []]);
});

test("a restart between two reads, or while signing in, is noticed too", async () => {
  const phone = await reading(5);
  const answer = phone.answer.bind(phone);
  phone.answer = async (path, options) => {
    if (path === "/tabs/1") phone.server.run = "run2";
    return answer(path, options);
  };
  phone.say("1", 1);
  phone.update();
  await phone.pass(5000);
  assert.deepEqual([phone.rows(), phone.shown()], [["1", "2"], []]);

  const before = await reading(5);
  before.server.run = "run2";
  const reloaded = new Phone(before);
  await reloaded.pass(2000);
  assert.deepEqual([reloaded.rows(), reloaded.shown()], [["1", "2"], []]);
});

test("an answer that comes after the sign-in ended is not shown", async () => {
  const phone = await reading(202);
  const answer = phone.answer.bind(phone);
  let deliver;
  phone.answer = async (path, options) => {
    const reply = await answer(path, options);
    if (path === "/tabs/1") await new Promise(resolve => { deliver = resolve; });
    return reply;
  };
  phone.say("1", 1);
  phone.update();
  await phone.pass(2000);
  phone.server.state = "signed out";
  phone.byId.earlier.click();
  await phone.settle();
  deliver();
  await phone.pass(5000);
  assert.deepEqual([phone.shown(), phone.rows()], [[], []]);
  assert.match(phone.status(), /sign-in has ended/);
});

test("a message sent as one plain text keeps its lines, one with blocks does not need to", async () => {
  const phone = new Phone();
  phone.open("1", 0);
  const plain = [{ kind: "text", value: "First.\nSecond." }];
  const blocks = [{ kind: "open", value: "p" }, ...plain, { kind: "close", value: "p" }];
  phone.server.tabs.get("1").items.push(
    { key: "1.0.0", label: "Assistant", tokens: plain },
    { key: "2.0.0", label: "Assistant", tokens: blocks },
    { key: "3.0.0", label: "Tool", tokens: plain },
  );
  await phone.pass(2000);
  phone.tap("1");
  await phone.pass(2000);
  const lines = phone.articles().map(node => node.children[1].className === "lines");
  assert.deepEqual(lines, [true, false, true]);
});
