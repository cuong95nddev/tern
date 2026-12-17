// A Tern chat drawn as a chat: the entries the server folds from the
// agent's lines (see chat.rs), the requests that wait for an answer, and a
// message box. app.js opens it (`ChatUI.open`) and passes the server's chat
// messages on (`ChatUI.onMessage`); what is sent goes by app.js's `send`.
"use strict";

const ChatUI = (() => {
  const $ = (id) => document.getElementById(id);
  // The chat shown, its entries as the server sent them, and its state.
  let id = null;
  let entries = [];
  let state = { busy: false, waiting: false };
  let mayType = false;
  // Tool rows the user opened, by tool id; thinking opened, by index.
  const opened = new Set();
  // Picks of the questions being answered: request id → question → labels.
  const picks = new Map();
  // Values of the forms being filled: request id → field → value.
  const forms = new Map();
  // Typed text that a redraw must keep: element key → value.
  const typed = new Map();

  const scroller = () => $("chat-scroll");

  function open(chatId) {
    id = chatId;
    entries = [];
    state = { busy: false, waiting: false };
    opened.clear();
    picks.clear();
    forms.clear();
    typed.clear();
    $("chat-list").replaceChildren();
    $("chat-loading").hidden = false;
    renderCompose();
  }

  function leave() {
    id = null;
    entries = [];
  }

  function setRole(canType) {
    mayType = canType;
    renderCompose();
    if (id != null) render(0);
  }

  function onMessage(m) {
    if (m.id !== id) return;
    if (m.t === "chat") {
      entries = m.entries;
      $("chat-loading").hidden = true;
      takeState(m);
      render(0, true);
      return;
    }
    // From `from` on, as they are now.
    const atEnd = nearEnd();
    entries = entries.slice(0, m.from).concat(m.entries);
    takeState(m);
    render(m.from, atEnd);
  }

  function takeState(m) {
    state = { busy: !!m.busy, waiting: !!m.waiting, model: m.model, mode: m.mode, title: m.title };
    renderCompose();
  }

  function nearEnd() {
    const s = scroller();
    return s.scrollHeight - s.scrollTop - s.clientHeight < 120;
  }

  // Draw the entries from `from` on (the ones before are as they were).
  function render(from, toEnd) {
    const list = $("chat-list");
    while (list.children.length > from) list.lastChild.remove();
    for (let i = from; i < entries.length; i++) list.append(row(entries[i], i));
    $("chat-working").hidden = !state.busy || state.waiting;
    if (toEnd) requestAnimationFrame(() => (scroller().scrollTop = scroller().scrollHeight));
  }

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }

  function button(label, cls, onclick) {
    const b = el("button", cls, label);
    b.type = "button";
    b.onclick = onclick;
    return b;
  }

  function row(e, i) {
    switch (e.kind) {
      case "user": {
        const r = el("div", "msg user");
        const b = el("div", "bubble");
        b.textContent = e.text;
        if (e.images) b.append(el("div", "meta", `${e.images} image${e.images === 1 ? "" : "s"}`));
        r.append(b);
        return r;
      }
      case "text": {
        const r = el("div", `msg agent ${e.streaming ? "streaming" : ""}`);
        r.append(markdown(e.text));
        return r;
      }
      case "thinking": {
        const r = el("div", "thinking");
        const key = `t${i}`;
        const head = button(e.streaming ? "Thinking…" : "Thought", "row-head", () => {
          if (!opened.delete(key)) opened.add(key);
          render(i);
        });
        r.append(head);
        if (opened.has(key)) r.append(el("div", "thinking-text", e.text));
        return r;
      }
      case "tool":
        return toolRow(e, i);
      case "ask":
        return askCard(e, i);
      case "elicit":
        return elicitCard(e, i);
      case "notice":
        return el("div", `notice ${e.error ? "bad" : ""}`, e.text);
      case "end": {
        const text = e.error ? `Failed: ${e.error}` : e.interrupted ? "Stopped" : `Worked for ${e.took}`;
        return el("div", `turn-end ${e.error ? "bad" : ""}`, text);
      }
      case "raw": {
        const r = el("details", "raw");
        r.append(el("summary", null, e.title), el("pre", null, e.body));
        return r;
      }
      default:
        return el("div");
    }
  }

  // Lucide icons, by what a tool does (summary::category).
  const TOOL_ICON = {
    read: '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>',
    search: '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>',
    list: '<path d="M3 12h18M3 6h18M3 18h18"/>',
    shell: '<path d="m4 17 6-6-6-6"/><path d="M12 19h8"/>',
    edit: '<path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 1 1 3 3L7 19l-4 1 1-4Z"/>',
    web: '<circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15 15 0 0 1 0 20 15 15 0 0 1 0-20"/>',
    mcp: '<path d="M12 22v-5"/><path d="M9 8V2"/><path d="M15 8V2"/><path d="M18 8v5a6 6 0 0 1-12 0V8Z"/>',
    agent: '<path d="M12 8V4H8"/><rect width="16" height="12" x="4" y="8" rx="2"/><path d="M2 14h2M20 14h2M15 13v2M9 13v2"/>',
    plan: '<path d="M9 11l3 3L22 4"/><path d="M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11"/>',
    other: '<circle cx="12" cy="12" r="3"/><path d="M12 1v4M12 19v4M4.2 4.2l2.8 2.8M17 17l2.8 2.8M1 12h4M19 12h4M4.2 19.8 7 17M17 7l2.8-2.8"/>',
  };

  function svgIcon(path) {
    const s = el("span", "ic");
    s.innerHTML = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${path}</svg>`;
    return s;
  }

  function toolRow(e, i) {
    const r = el("div", `tool ${e.running ? "running" : ""} ${e.error ? "failed" : ""}`);
    const head = el("button", "row-head");
    head.type = "button";
    head.append(svgIcon(TOOL_ICON[e.category] || TOOL_ICON.other));
    const words = el("span", "words");
    if (e.verb) words.append(el("span", "verb", e.verb + " "));
    words.append(el("span", "target", e.target));
    head.append(words);
    if (e.added != null && (e.added || e.removed)) {
      const c = el("span", "counts");
      c.append(el("span", "add", `+${e.added}`), el("span", "del", ` −${e.removed}`));
      head.append(c);
    }
    if (e.running) head.append(el("span", "spinner"));
    const key = e.id || `${e.name}:${e.target}`;
    head.onclick = () => {
      if (!opened.delete(key)) opened.add(key);
      render(i);
    };
    r.append(head);
    // A running command shows what it prints; the rest open on a tap.
    if (e.running && e.output) r.append(el("pre", "output live", e.output));
    if (opened.has(key)) {
      if (e.patch) r.append(diff(e.patch));
      else if (e.detail) r.append(el("pre", "output", e.detail));
      if (!e.running && e.output && !e.detail) r.append(el("pre", "output", e.output));
    }
    return r;
  }

  function diff(patch) {
    const pre = el("pre", "output diff");
    for (const line of patch.split("\n")) {
      const cls = line.startsWith("+") ? "add" : line.startsWith("-") ? "del" : line.startsWith("@@") ? "hunk" : "";
      pre.append(el("span", cls, line + "\n"));
    }
    return pre;
  }

  function answered(text) {
    return el("div", "answered", text);
  }

  function askCard(e, i) {
    const card = el("div", `card ask ${e.answer ? "settled" : ""}`);
    if (e.questions && e.questions.length) return questionCard(e, i, card);
    if (e.tool === "ExitPlanMode") {
      card.append(el("div", "card-title", "Plan"));
      if (e.plan) card.append(markdown(e.plan));
      if (e.answer) {
        card.append(answered(e.answer === "allowed" || e.answer === "allowed for the session" ? "Approved" : e.answer === "denied" ? "Kept planning" : "Withdrawn"));
        return card;
      }
      if (!mayType) return card;
      const actions = el("div", "actions");
      actions.append(
        button("Approve", "primary", () => answer(e, "allow")),
        button("Keep planning", null, () => answer(e, "deny", textOf(`deny:${e.request_id}`))),
      );
      card.append(denyBox(e), actions);
      return card;
    }
    const title = el("div", "card-title");
    title.append(el("span", "verb", `${e.verb || e.tool} `), el("span", "target", e.target));
    card.append(title);
    if (e.detail) card.append(el("pre", "output", e.detail));
    if (e.answer) {
      card.append(answered(e.answer[0].toUpperCase() + e.answer.slice(1)));
      return card;
    }
    if (!mayType) {
      card.append(el("div", "answered", "Waiting for an answer"));
      return card;
    }
    const actions = el("div", "actions");
    actions.append(button("Allow", "primary", () => answer(e, "allow")));
    if (e.session) actions.append(button("Allow for this session", null, () => answer(e, "session")));
    actions.append(button("Deny", "danger", () => answer(e, "deny", textOf(`deny:${e.request_id}`))));
    card.append(denyBox(e), actions);
    return card;
  }

  // What to tell the agent instead, with a denial.
  function denyBox(e) {
    const key = `deny:${e.request_id}`;
    const box = el("input", "field");
    box.placeholder = "Tell it what to do instead (optional)";
    box.value = typed.get(key) || "";
    box.oninput = () => typed.set(key, box.value);
    return box;
  }

  function textOf(key) {
    return (typed.get(key) || "").trim() || null;
  }

  function questionCard(e, i, card) {
    const mine = picks.get(e.request_id) || new Map();
    picks.set(e.request_id, mine);
    for (const q of e.questions) {
      const key = q.text || q.header;
      if (q.header) card.append(el("div", "card-kicker", q.header));
      card.append(el("div", "card-title", q.text));
      const given = e.answers && e.answers[key];
      const chosen = mine.get(key) || new Set(given == null ? [] : [].concat(given));
      mine.set(key, chosen);
      const opts = el("div", "options");
      for (const label of q.options) {
        const b = button(label, `option ${chosen.has(label) ? "on" : ""}`, () => {
          if (e.answer || !mayType) return;
          if (q.multi) {
            if (!chosen.delete(label)) chosen.add(label);
          } else {
            const was = chosen.has(label);
            chosen.clear();
            if (!was) chosen.add(label);
          }
          render(i);
        });
        b.disabled = !!e.answer || !mayType;
        opts.append(b);
      }
      card.append(opts);
      if (!e.answer && mayType) {
        const tkey = `q:${e.request_id}:${key}`;
        const other = el("input", "field");
        other.placeholder = "Other answer";
        other.value = typed.get(tkey) || "";
        other.oninput = () => typed.set(tkey, other.value);
        card.append(other);
      }
    }
    if (e.answer) {
      card.append(answered(e.answer === "answered" ? "Answered" : e.answer[0].toUpperCase() + e.answer.slice(1)));
      return card;
    }
    if (!mayType) return card;
    const actions = el("div", "actions");
    actions.append(
      button("Send answers", "primary", () => {
        const answers = {};
        for (const q of e.questions) {
          const key = q.text || q.header;
          const list = [...(mine.get(key) || [])];
          const other = (typed.get(`q:${e.request_id}:${key}`) || "").trim();
          if (other) list.push(other);
          if (list.length) answers[key] = q.multi ? list : list[0];
        }
        if (!Object.keys(answers).length) return;
        send({ t: "answer", request_id: e.request_id, choice: "answers", answers });
      }),
      button("Skip", null, () => answer(e, "deny")),
    );
    card.append(actions);
    return card;
  }

  function answer(e, choice, text) {
    send({ t: "answer", request_id: e.request_id, choice, text: text || undefined });
  }

  function elicitCard(e, i) {
    const card = el("div", `card ask ${e.answer ? "settled" : ""}`);
    card.append(el("div", "card-kicker", e.server), el("div", "card-title", e.message));
    if (e.answer) {
      card.append(answered(e.answer[0].toUpperCase() + e.answer.slice(1)));
      return card;
    }
    if (!mayType) return card;
    const values = forms.get(e.request_id) || {};
    forms.set(e.request_id, values);
    if (e.url) {
      const a = el("a", "link", "Open the page");
      if (/^https?:\/\//.test(e.url)) {
        a.href = e.url;
        a.target = "_blank";
        a.rel = "noopener noreferrer";
      }
      card.append(a);
    }
    for (const f of e.fields) {
      const label = el("label", "form-field");
      label.append(el("span", "form-label", f.title + (f.required ? " *" : "")));
      if (f.description) label.append(el("span", "form-help", f.description));
      if (!(f.name in values) && f.default != null) values[f.name] = f.default;
      if (f.kind === "bool") {
        const box = el("input");
        box.type = "checkbox";
        box.checked = !!values[f.name];
        box.onchange = () => (values[f.name] = box.checked);
        label.append(box);
      } else if (f.kind === "choice") {
        const opts = el("div", "options");
        const cur = () => [].concat(values[f.name] ?? []);
        for (const o of f.options) {
          const on = cur().some((v) => JSON.stringify(v) === JSON.stringify(o.value));
          opts.append(button(o.label, `option ${on ? "on" : ""}`, () => {
            if (f.many) {
              const list = cur().filter((v) => JSON.stringify(v) !== JSON.stringify(o.value));
              values[f.name] = on ? list : list.concat([o.value]);
            } else {
              values[f.name] = o.value;
            }
            render(i);
          }));
        }
        label.append(opts);
      } else {
        const box = el("input", "field");
        box.type = f.kind === "text" ? "text" : "number";
        box.value = values[f.name] ?? "";
        box.oninput = () => {
          const v = box.value;
          values[f.name] = f.kind === "text" ? v : v === "" ? undefined : Number(v);
        };
        label.append(box);
      }
      card.append(label);
    }
    const actions = el("div", "actions");
    actions.append(
      button(e.url ? "Done" : "Send", "primary", () => {
        const out = {};
        for (const f of e.fields) if (values[f.name] !== undefined && values[f.name] !== "") out[f.name] = values[f.name];
        send({ t: "elicit", request_id: e.request_id, values: out });
      }),
      button("Decline", null, () => send({ t: "elicit", request_id: e.request_id })),
    );
    card.append(actions);
    return card;
  }

  // ---- Markdown -----------------------------------------------------------
  // Enough of it for an agent's replies: headings, lists, quotes, code
  // blocks, tables, inline code, emphasis, links. Built as elements, never
  // as HTML: the text can't inject anything.

  function markdown(src) {
    const root = el("div", "md");
    const lines = src.replace(/\r\n?/g, "\n").split("\n");
    let i = 0;
    let para = [];
    let list = null;
    const flush = () => {
      if (para.length) {
        const p = el("p");
        inline(p, para.join("\n"));
        root.append(p);
        para = [];
      }
    };
    const endList = () => (list = null);
    while (i < lines.length) {
      const line = lines[i];
      const fence = line.match(/^\s*(```|~~~)\s*([\w+-]*)/);
      if (fence) {
        flush();
        endList();
        const code = [];
        i++;
        while (i < lines.length && !lines[i].trim().startsWith(fence[1])) code.push(lines[i++]);
        i++;
        const pre = el("pre", "code");
        pre.append(el("code", null, code.join("\n")));
        root.append(pre);
        continue;
      }
      const h = line.match(/^(#{1,6})\s+(.*)$/);
      if (h) {
        flush();
        endList();
        const e = el(`h${Math.min(6, h[1].length + 2)}`);
        inline(e, h[2]);
        root.append(e);
        i++;
        continue;
      }
      if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
        flush();
        endList();
        root.append(el("hr"));
        i++;
        continue;
      }
      if (/^\s*\|.*\|\s*$/.test(line) && i + 1 < lines.length && /^\s*\|?\s*:?-{2,}/.test(lines[i + 1])) {
        flush();
        endList();
        const cells = (l) => l.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());
        const table = el("table");
        const head = el("tr");
        for (const c of cells(line)) {
          const th = el("th");
          inline(th, c);
          head.append(th);
        }
        table.append(head);
        i += 2;
        while (i < lines.length && /^\s*\|.*\|\s*$/.test(lines[i])) {
          const tr = el("tr");
          for (const c of cells(lines[i])) {
            const td = el("td");
            inline(td, c);
            tr.append(td);
          }
          table.append(tr);
          i++;
        }
        const wrap = el("div", "table");
        wrap.append(table);
        root.append(wrap);
        continue;
      }
      const item = line.match(/^(\s*)([-*+]|\d+[.)])\s+(.*)$/);
      if (item) {
        flush();
        const ordered = /\d/.test(item[2]);
        if (!list || list.ordered !== ordered) {
          list = { ordered, node: el(ordered ? "ol" : "ul") };
          if (ordered) list.node.start = parseInt(item[2], 10) || 1;
          root.append(list.node);
        }
        const li = el("li");
        const task = item[3].match(/^\[([ xX])\]\s+(.*)$/);
        if (task) {
          li.className = "task";
          li.append(el("span", `box ${task[1] === " " ? "" : "on"}`, task[1] === " " ? "☐ " : "☑ "));
          inline(li, task[2]);
        } else {
          inline(li, item[3]);
        }
        list.node.append(li);
        i++;
        continue;
      }
      if (/^\s*>/.test(line)) {
        flush();
        endList();
        const quote = [];
        while (i < lines.length && /^\s*>/.test(lines[i])) quote.push(lines[i++].replace(/^\s*>\s?/, ""));
        const q = el("blockquote");
        q.append(markdown(quote.join("\n")));
        root.append(q);
        continue;
      }
      if (!line.trim()) {
        flush();
        endList();
        i++;
        continue;
      }
      // A list item's next line goes on in it.
      if (list && para.length === 0 && /^\s{2,}\S/.test(line)) {
        const last = list.node.lastChild;
        last.append(document.createTextNode(" "));
        inline(last, line.trim());
        i++;
        continue;
      }
      endList();
      para.push(line);
      i++;
    }
    flush();
    return root;
  }

  // Inline code, links, bold, italic, strikethrough, in that order of
  // precedence; the rest as text.
  function inline(parent, text) {
    const re = /(`+)([\s\S]*?[^`])\1(?!`)|\[([^\]]+)\]\(([^)\s]+)\)|(https?:\/\/[^\s<>()]+[^\s<>().,;:!?'"])|\*\*([\s\S]+?)\*\*|__([\s\S]+?)__|(?<![\w*])\*(?!\s)([^*]+?)\*(?![\w*])|(?<!\w)_(?!\s)([^_]+?)_(?!\w)|~~([\s\S]+?)~~/g;
    let last = 0;
    for (const m of text.matchAll(re)) {
      if (m.index > last) addText(parent, text.slice(last, m.index));
      if (m[2] != null) parent.append(el("code", null, m[2]));
      else if (m[3] != null) parent.append(link(m[4], m[3]));
      else if (m[5] != null) parent.append(link(m[5], m[5]));
      else if (m[6] != null || m[7] != null) {
        const b = el("strong");
        inline(b, m[6] ?? m[7]);
        parent.append(b);
      } else if (m[8] != null || m[9] != null) {
        const it = el("em");
        inline(it, m[8] ?? m[9]);
        parent.append(it);
      } else if (m[10] != null) {
        const s = el("s");
        inline(s, m[10]);
        parent.append(s);
      }
      last = m.index + m[0].length;
    }
    if (last < text.length) addText(parent, text.slice(last));
  }

  function addText(parent, text) {
    const parts = text.split("\n");
    parts.forEach((p, i) => {
      if (i) parent.append(el("br"));
      if (p) parent.append(document.createTextNode(p));
    });
  }

  function link(href, label) {
    if (!/^https?:\/\//i.test(href)) return el("span", "path", label);
    const a = el("a", null, label);
    a.href = href;
    a.target = "_blank";
    a.rel = "noopener noreferrer";
    return a;
  }

  // ---- The message box -----------------------------------------------------

  function renderCompose() {
    const box = $("chat-text");
    const go = $("chat-send");
    if (!box) return;
    $("chat-compose").hidden = !mayType;
    $("chat-view-only").hidden = mayType;
    const stop = state.busy && !box.value.trim();
    go.textContent = stop ? "Stop" : "Send";
    go.classList.toggle("danger", stop);
    go.disabled = !stop && !box.value.trim();
    box.placeholder = state.waiting ? "Answer the request above, or send a message" : state.busy ? "Queue a message" : "Message";
    $("chat-working").hidden = !state.busy || state.waiting;
  }

  function submit() {
    const box = $("chat-text");
    const text = box.value.trim();
    if (!text) {
      if (state.busy) send({ t: "stop" });
      return;
    }
    send({ t: "say", text });
    box.value = "";
    box.style.height = "auto";
    renderCompose();
    requestAnimationFrame(() => (scroller().scrollTop = scroller().scrollHeight));
  }

  function init() {
    const box = $("chat-text");
    box.addEventListener("input", () => {
      box.style.height = "auto";
      box.style.height = `${box.scrollHeight}px`;
      renderCompose();
    });
    box.addEventListener("keydown", (e) => {
      // A phone's Enter makes a new line; a keyboard's sends.
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing && matchMedia("(pointer: fine)").matches) {
        e.preventDefault();
        submit();
      }
    });
    $("chat-compose").onsubmit = (e) => {
      e.preventDefault();
      submit();
    };
  }

  return { open, leave, onMessage, setRole, init, markdown, get id() { return id; }, get state() { return state; } };
})();
