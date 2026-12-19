// A Tern chat drawn as a chat: the timeline's rows the server builds as
// the chat tab does (see chat.rs), and the message box's place (the
// composer, or the card of the request that waits for an answer), all
// drawn with the app's own templates (template.js). app.js opens it
// (`ChatUI.open`) and passes the server's chat messages on
// (`ChatUI.onMessage`); what is sent goes by app.js's `send`.
"use strict";

const ChatUI = (() => {
  const $ = (id) => document.getElementById(id);
  // The chat shown and its agent.
  let id = null;
  let agent = "";
  // The timeline's rows, as the server sent them.
  let rows = [];
  // The message box's place as the server sent it: {vars, slots}.
  let foot = null;
  // The foot as last drawn: drawn again only when it changes.
  let footKey = "";
  // The request the cards were last drawn for: a new one starts afresh.
  let footFor = null;
  let state = { busy: false, waiting: false };
  let mayType = false;
  // Words typed in a form's field, until the server has them: key → words.
  const typed = new Map();

  const scroller = () => $("chat-scroll");

  // The text boxes the cards' slots hold: made once, moved into each
  // drawing, so what is typed and the caret stay.
  const boxes = {};
  function textBox(cls, rows, max, placeholder) {
    const t = document.createElement("textarea");
    t.className = `tpl-textarea ${cls}`;
    t.rows = rows;
    t.spellcheck = true;
    t.placeholder = placeholder;
    t.dataset.max = String(max);
    t.addEventListener("input", () => grow(t));
    return t;
  }
  // As tall as its lines, up to its most.
  function grow(t) {
    t.style.height = "auto";
    const line = parseFloat(getComputedStyle(t).lineHeight) || 20;
    t.style.height = `${Math.min(t.scrollHeight, line * +t.dataset.max)}px`;
    t.style.overflowY = t.scrollHeight > line * +t.dataset.max ? "auto" : "hidden";
  }

  // A keyboard's Enter does what the app's does; a phone's makes a new line.
  const enterSends = (e) => e.key === "Enter" && !e.shiftKey && !e.isComposing && matchMedia("(pointer: fine)").matches;

  function open(chatId) {
    id = chatId;
    rows = [];
    foot = null;
    footKey = "";
    footFor = null;
    // Each time: the app's theme may have changed.
    fetch("/chat/look", { cache: "no-store" })
      .then((r) => (r.ok ? r.json() : Promise.reject(new Error(`the look: ${r.status}`))))
      .then((l) => {
        Tpl.setLook(l);
        dress(l);
        if (id === chatId) {
          footKey = "";
          render(0);
        }
      })
      .catch((e) => console.warn("chat: no look from the app", e));
    state = { busy: false, waiting: false };
    typed.clear();
    boxes.input.value = "";
    boxes.reply.value = "";
    boxes.answer.value = "";
    $("chat-list").replaceChildren();
    $("chat-foot").replaceChildren();
    $("chat-loading").hidden = false;
  }

  function leave() {
    id = null;
    rows = [];
    foot = null;
  }

  // The chat's page in the app's colors and fonts.
  function dress(l) {
    const v = $("chat-view").style;
    v.setProperty("--chat-bg", l.colors.background);
    v.setProperty("--chat-fg", l.colors.foreground);
    v.setProperty("--chat-font", l.fonts.ui === ".SystemUIFont" ? "system-ui, -apple-system, sans-serif" : `"${l.fonts.ui}", system-ui, sans-serif`);
    v.setProperty("--chat-size", `${l.fonts.size}px`);
    v.setProperty("--chat-mono", `"${l.fonts.mono}", ui-monospace, Menlo, monospace`);
    v.setProperty("--chat-mono-size", `${l.fonts.mono_size}px`);
    v.setProperty("--chat-muted", l.colors.muted_foreground);
    v.setProperty("--tpl-input", l.colors.input);
    v.setProperty("--tpl-ring", l.colors.ring);
    v.setProperty("--tpl-add-bg", l.colors.success.replace(/,[\d.]+\)$/, ",0.14)"));
    v.setProperty("--tpl-del-bg", l.colors.danger.replace(/,[\d.]+\)$/, ",0.14)"));
  }

  function setRole(canType) {
    mayType = canType;
    $("chat-view-only").hidden = mayType;
    if (id != null) {
      footKey = "";
      render(0);
    }
  }

  function onMessage(m) {
    if (m.id !== id) return;
    if (m.t === "chat") {
      rows = m.rows || [];
      if (m.agent) agent = m.agent;
      $("chat-loading").hidden = true;
      takeState(m);
      render(0, true);
      return;
    }
    // From `rows_from` on, as they are now.
    const atEnd = nearEnd();
    rows = rows.slice(0, m.rows_from).concat(m.rows || []);
    takeState(m);
    render(m.rows_from ?? 0, atEnd);
  }

  function takeState(m) {
    state = { busy: !!m.busy, waiting: !!m.waiting, model: m.model, mode: m.mode, title: m.title };
    if (m.foot) foot = m.foot;
  }

  function nearEnd() {
    const s = scroller();
    return s.scrollHeight - s.scrollTop - s.clientHeight < 120;
  }

  // What has the focus in `root`, by its key, to give it back once `root`
  // is drawn again.
  function keepFocus(root, draw) {
    const a = document.activeElement;
    const key = a && root.contains(a) ? a.dataset.key || (Object.values(boxes).includes(a) ? a : null) : null;
    const sel = key && typeof a.selectionStart === "number" ? [a.selectionStart, a.selectionEnd] : null;
    draw();
    if (!key) return;
    const e = typeof key === "string" ? root.querySelector(`[data-key="${CSS.escape(key)}"]`) : key;
    if (!e || !root.contains(e)) return;
    e.focus({ preventScroll: true });
    if (sel) e.setSelectionRange(sel[0], sel[1]);
  }

  // A row of the app's that doesn't fit the phone's width wraps: what
  // grows in it (a reply box) takes a line of its own, the rest goes under
  // it. Outer rows first, as each one wrapped makes room in those inside.
  function fit(root) {
    for (const e of root.querySelectorAll(".tpl")) {
      if (e.style.flexDirection !== "row" || e.style.flexWrap === "wrap") continue;
      if (e.scrollWidth <= e.clientWidth + 1) continue;
      e.style.flexWrap = "wrap";
      e.style.rowGap = e.style.rowGap || e.style.gap || "6px";
      let grows = false;
      for (const c of e.children) {
        if (parseFloat(getComputedStyle(c).flexGrow) > 0) {
          c.style.flexBasis = "100%";
          grows = true;
        }
      }
      // The buttons under a reply box keep to the right, as beside it.
      if (grows) e.style.justifyContent = "flex-end";
    }
  }

  // Draw the rows from `from` on (the ones before are as they were), and
  // the message box's place.
  function render(from, toEnd) {
    const list = $("chat-list");
    if (!Tpl.look) return;
    keepFocus(list, () => {
      while (list.children.length > from) list.lastChild.remove();
      for (let i = from; i < rows.length; i++) list.append(drawRow(rows[i]) || document.createElement("div"));
    });
    for (let i = from; i < list.children.length; i++) fit(list.children[i]);
    drawFoot();
    if (toEnd) requestAnimationFrame(() => (scroller().scrollTop = scroller().scrollHeight));
  }

  // The values every row may read beside its own: the app's terminal
  // colors and fonts, and what this page doesn't do (copied, rewind).
  function pageVars() {
    const l = Tpl.look;
    return { mono: l.fonts.mono, term_bg: l.terminal.bg, term_fg: l.terminal.fg, term_prompt: l.terminal.prompt, copied: false, found: false, rewind: false };
  }

  const toggle = (what) => send({ t: "toggle", what });

  // Row `r` drawn with its template, its frames, buttons and slots doing
  // what the chat tab's do.
  function drawRow(r) {
    // Settings ▸ Agents ▸ Opened pull requests, off.
    if (r.t === "chat.prs" && Tpl.look && Tpl.look.show_opened_prs === false) return null;
    if (r.t == null) {
      console.warn("chat: a row with no template", r.key);
      return null;
    }
    const scope = { vars: Object.assign(pageVars(), r.vars), slots: r.slots || {} };
    // The turn that works: its time goes on between the server's messages.
    if (r.vars.working_ms != null) {
      if (r.at == null) r.at = Date.now();
      scope.vars.label = `Working for ${turnTime(r.vars.working_ms + Date.now() - r.at)}`;
    }
    let drawn = null;
    const copyText = () => (r.slots && r.slots.markdown && r.slots.markdown.markdown) || r.vars.text || (r.slots && r.slots.diff && r.slots.diff.patch) || "";
    const body = r.vars.entry ?? entryOf(r);
    const form = (m) => send(Object.assign({ t: "form", entry: body }, m));
    drawn = Tpl.render(r.t, scope, {
      frame(name, el, _scope, get) {
        if (name === "toggle" && r.toggle) {
          el.classList.add("tpl-press");
          el.addEventListener("click", (e) => {
            e.stopPropagation();
            toggle(r.toggle);
          });
        } else if (name === "open_agent" && r.agent) {
          // A subagent's card opens its conversation in this one's place.
          el.classList.add("tpl-press");
          el.addEventListener("click", (e) => {
            e.stopPropagation();
            toggle(`Agent:${r.agent}`);
          });
        } else if (name === "prs_toggle") {
          el.classList.add("tpl-press");
          el.addEventListener("click", () => toggle(`PullRequests:${body}`));
        } else if (name === "pr_open") {
          // A pull request a turn opened: its page, in a tab of its own.
          const url = String(get("url") || "");
          if (/^https?:\/\//.test(url)) {
            el.classList.add("tpl-press");
            el.addEventListener("click", () => window.open(url, "_blank", "noopener"));
          }
        } else if (name.startsWith("scroll_")) el.classList.add("tpl-scroll");
      },
      button(name, el, item) {
        const v = (item && item.vars) || {};
        if (name === "copy") el.addEventListener("click", () => navigator.clipboard && navigator.clipboard.writeText(copyText()));
        else if (name === "to_top") el.addEventListener("click", () => drawn && drawn.scrollIntoView({ block: "start", behavior: "smooth" }));
        else if (name === "diff_toggle") el.addEventListener("click", () => toggle(`DiffFile:${body}:${item.index || 0}`));
        else if (name === "diff_more") el.addEventListener("click", () => toggle(`DiffAll:${body}`));
        else if (name === "toggle" && r.toggle) el.addEventListener("click", () => toggle(r.toggle));
        // A form's: a value picked, sent, declined, its page opened.
        else if (name === "option") {
          if (!mayType) el.disabled = true;
          el.addEventListener("click", () => {
            let value = null;
            try {
              value = JSON.parse(v.pick);
            } catch (_) {
              return;
            }
            form({ pick: [v.field, value] });
          });
        } else if (name === "submit" || name === "decline") {
          if (!mayType) el.disabled = true;
          el.addEventListener("click", () => {
            flushForm();
            form({ submit: name === "submit" });
          });
        } else if (name === "open_url") {
          const url = r.vars.url || "";
          el.addEventListener("click", () => {
            if (/^https?:\/\//i.test(url)) window.open(url, "_blank", "noopener,noreferrer");
          });
        }
        // Rewinding is the computer's.
        else if (name === "rewind") el.hidden = true;
      },
      slot(name, item) {
        const slots = r.slots || {};
        switch (name) {
          case "markdown": {
            const md = slots.markdown;
            if (!md) return null;
            const m = markdown(md.markdown || "", { breaks: !!md.breaks, mermaid: md.mermaid || [] });
            if (md.streaming) m.classList.add("streaming");
            return m;
          }
          case "output":
            return slots.output ? el("pre", "tpl-output", slots.output.text) : null;
          case "diff": {
            const patch = (item.vars && item.vars.patch) || (slots.diff && slots.diff.patch);
            return patch ? diff(patch) : null;
          }
          case "icon":
            return Tpl.icon("file");
          case "input":
            return formInput(body, item.vars || {});
          default:
            return null;
        }
      },
    });
    return drawn;
  }

  // As the app writes a turn's time (timeline::turn_time).
  function turnTime(ms) {
    const t = Math.floor(ms / 1000);
    const h = Math.floor(t / 3600);
    const m = Math.floor(t / 60) % 60;
    const sec = t % 60;
    return h > 0 ? `${h}h ${m}m ${sec}s` : m > 0 ? `${m}m ${sec}s` : `${sec}s`;
  }

  // Each second, the rows of a turn that works are drawn again.
  setInterval(() => {
    if (!Tpl.look || id == null) return;
    const list = $("chat-list");
    rows.forEach((r, i) => {
      if (r.vars && r.vars.working_ms != null && list.children[i]) {
        const e = drawRow(r);
        if (e) list.children[i].replaceWith(e);
      }
    });
  }, 1000);

  // The entry a row is about: its key is the row as the server names it
  // (`Text { ix: 4, .. }`, `Elicit(5)`).
  const entryOf = (r) => {
    const m = /\d+/.exec(r.key);
    return m ? +m[0] : -1;
  };

  // A form's text field: what is typed goes to the server a moment after.
  let formTimer = null;
  let formSend = null;
  function flushForm() {
    clearTimeout(formTimer);
    if (formSend) formSend();
    formSend = null;
  }
  function formInput(entry, v) {
    const key = `form:${entry}:${v.field}`;
    const box = document.createElement("input");
    box.className = "tpl-field";
    box.dataset.key = key;
    box.value = typed.has(key) ? typed.get(key) : v.value || "";
    box.placeholder = v.description || "";
    box.disabled = !mayType;
    box.addEventListener("input", () => {
      typed.set(key, box.value);
      clearTimeout(formTimer);
      formSend = () => {
        send({ t: "form", entry, text: [v.field, box.value] });
        typed.delete(key);
      };
      formTimer = setTimeout(flushForm, 300);
    });
    return box;
  }

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }

  // A patch as the chat tab's diff shows it: its hunks' lines, added and
  // removed ones tinted, without the file's header.
  function diff(patch) {
    const pre = el("pre", "output diff");
    let header = true;
    for (const line of patch.split("\n")) {
      if (line.startsWith("@@")) header = false;
      if (header) continue;
      const cls = line.startsWith("+") ? "add" : line.startsWith("-") ? "del" : line.startsWith("@@") ? "hunk" : "";
      pre.append(el("span", cls, line + "\n"));
    }
    return pre;
  }

  // ---- Markdown -----------------------------------------------------------
  // Enough of it for an agent's replies: headings, lists, quotes, code
  // blocks, tables, inline code, emphasis, links. Built as elements, never
  // as HTML: the text can't inject anything.

  // `breaks`: each line break in a paragraph kept (a message the user typed).
  function markdown(src, opts = {}) {
    const root = el("div", "md");
    const lines = src.replace(/\r\n?/g, "\n").split("\n");
    let i = 0;
    let para = [];
    let list = null;
    const flush = () => {
      if (para.length) {
        const p = el("p");
        if (opts.breaks) {
          para.forEach((line, n) => {
            if (n) p.append(el("br"));
            inline(p, line);
          });
        } else {
          inline(p, para.join("\n"));
        }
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
        const closed = i < lines.length;
        i++;
        // A closed Mermaid block the server drew: its diagram, as the tab shows it.
        if (closed && fence[2].toLowerCase() === "mermaid" && opts.mermaid) {
          const svg = opts.mermaid[(opts.mermaidAt = (opts.mermaidAt ?? -1) + 1)];
          if (svg) {
            const fig = el("div", "mermaid");
            const img = el("img");
            img.alt = "Diagram";
            img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg);
            fig.append(img);
            root.append(fig);
            continue;
          }
        }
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
        q.append(markdown(quote.join("\n"), opts));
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

  // ---- The message box's place ---------------------------------------------
  // The chat template's `foot`: the composer, or the open request's card
  // (`chat.approval`, `chat.question`, its strip), with the values the
  // server sent and the page's own (what is typed), as the chat tab's.

  const words = (t) => t.value.trim() !== "";
  const agentName = () => (agent ? agent[0].toUpperCase() + agent.slice(1) : "the agent");

  function footVars() {
    const v = Object.assign(pageVars(), foot.vars);
    const typedIn = words(boxes.input);
    v.typed = typedIn;
    v.stops = !!v.busy && !typedIn && !!v.can_stop;
    v.ask_words = words(boxes.reply);
    v.send_tip = v.busy ? "Queue this message" : "Send";
    return v;
  }

  // Over a subagent's conversation: back to the one that started it, how it stands.
  let headKey = null;
  function drawHead(vars) {
    const holder = $("chat-head");
    if (!holder) return;
    const key = vars.viewing ? JSON.stringify(vars) : null;
    if (key === headKey) return;
    headKey = key;
    holder.replaceChildren();
    holder.hidden = !vars.viewing;
    if (!vars.viewing) return;
    const e = Tpl.render("chat.agent_head", { vars, slots: {} }, {
      frame() {},
      button(name, el) {
        if (name === "agent_back") el.addEventListener("click", () => toggle("AgentBack"));
        else el.hidden = true;
      },
    });
    if (e) holder.append(e);
  }

  function drawFoot() {
    const holder = $("chat-foot");
    if (!Tpl.look || !foot) return;
    const vars = footVars();
    drawHead(vars);
    // A new request: its boxes start empty.
    const req = vars.request_id || null;
    if (req !== footFor) {
      footFor = req;
      boxes.reply.value = "";
      boxes.answer.value = "";
      clearTimeout(answerTimer);
      boxes.reply.placeholder = vars.ask_plan ? `Or tell ${agentName()} what to change…` : `Or tell ${agentName()} what to do instead…`;
    }
    const card = !!vars.asking || !!vars.questioning;
    // One that only watches sees the cards, not the composer.
    const key = JSON.stringify([vars, foot.slots, mayType, agent]);
    if (key === footKey) return;
    footKey = key;
    keepFocus(holder, () => {
      holder.replaceChildren();
      if (!card && !mayType) return;
      const e = Tpl.renderFrame("chat", "foot", { vars, slots: foot.slots || {} }, footHooks(vars));
      if (e) holder.append(e);
    });
    fit(holder);
    for (const b of Object.values(boxes)) if (b.isConnected) grow(b);
  }

  function answer(choice, text) {
    if (!footFor) return;
    send({ t: "answer", request_id: footFor, choice, text: text || undefined });
  }

  function denyWithWords() {
    const w = boxes.reply.value.trim();
    if (!w) return;
    boxes.reply.value = "";
    answer("deny", w);
  }

  const question = (m) => send(Object.assign({ t: "question" }, m));

  // The words typed for the question shown go to the server a moment after.
  let answerTimer = null;
  function flushAnswer() {
    clearTimeout(answerTimer);
    answerTimer = null;
    question({ typed: boxes.answer.value });
  }

  function footHooks(vars) {
    const step = Math.max(0, (parseInt(vars.q_pos, 10) || 1) - 1);
    let advance = null;
    return {
      frame(name, el, item, get) {
        switch (name) {
          case "q_option":
            el.classList.add("tpl-press");
            el.addEventListener("click", () => {
              if (!mayType) return;
              question({ pick: item.index });
              // One answer, newly picked: the card goes on a moment later.
              if (!get("q_multi") && !get("on")) {
                clearTimeout(advance);
                advance = setTimeout(() => question({ advance: true }), 200);
              }
            });
            break;
          case "q_typed":
            el.addEventListener("click", () => mayType && boxes.answer.focus());
            break;
          case "q_strip":
            el.classList.add("tpl-press");
            el.addEventListener("click", () => question({ fold: false }));
            break;
          // A subagent running in the background opens its conversation.
          case "background_open": {
            const tools = (foot.slots && foot.slots.background_agents) || [];
            const tool = tools[(item && item.index) || 0];
            if (tool) {
              el.classList.add("tpl-press");
              el.addEventListener("click", () => toggle(`Agent:${tool}`));
            }
            break;
          }
          case "ask_content":
            el.classList.add("tpl-scroll");
            break;
          default:
            if (name.startsWith("scroll_")) el.classList.add("tpl-scroll");
        }
      },
      button(name, el, item) {
        const on = (f) => el.addEventListener("click", f);
        // What only shows here: q_fold folds the card on the computer too.
        if (!mayType && name !== "ask_details" && name !== "q_fold" && name !== "q_prev" && name !== "q_next" && name !== "agent_back" && name !== "background_details") {
          el.disabled = true;
          return;
        }
        switch (name) {
          case "agent_back":
            on(() => toggle("AgentBack"));
            break;
          // The work running in the background: listed, stopped.
          case "background_details":
            on(() => toggle("Background"));
            break;
          case "background_stop":
            on(() => send({ t: "stoptask" }));
            break;
          case "background_stop_one": {
            const ids = (foot.slots && foot.slots.background_ids) || [];
            const task = ids[(item && item.index) || 0];
            on((e) => {
              e.stopPropagation();
              if (task) send({ t: "stoptask", task });
            });
            break;
          }
          case "send":
            on(submit);
            break;
          case "stop":
            on(() => send({ t: "stop" }));
            break;
          case "ask_allow":
            on(() => answer("allow"));
            break;
          case "ask_allow_session":
            on(() => answer("session"));
            break;
          case "ask_deny":
            on(() => answer("deny"));
            break;
          case "ask_deny_words":
            on(denyWithWords);
            break;
          case "ask_clear":
            on(() => {
              boxes.reply.value = "";
              grow(boxes.reply);
              drawFoot();
              boxes.reply.focus();
            });
            break;
          case "ask_cancel":
            on(() => {
              answer("deny");
              send({ t: "stop" });
            });
            break;
          case "ask_details":
            on(() => toggle(`Prompt:${vars.ask_ix}`));
            break;
          case "q_prev":
          case "q_back":
            on(() => question({ go: Math.max(0, step - 1) }));
            break;
          case "q_next":
            on(() => question({ go: step + 1 }));
            break;
          case "q_confirm":
            on(() => {
              if (answerTimer) flushAnswer();
              question({ advance: true });
            });
            break;
          case "q_fold":
            on(() => question({ fold: true }));
            break;
          case "q_cancel":
            on(() => answer("deny"));
            break;
          // The model and the permissions are picked on the computer.
          case "mode":
          case "exit_plan":
          case "attach":
            el.disabled = true;
            break;
        }
      },
      slot(name) {
        const slots = foot.slots || {};
        switch (name) {
          case "input":
            return mayType ? boxes.input : null;
          case "reply":
            return mayType ? boxes.reply : null;
          case "answer":
            return mayType ? boxes.answer : null;
          case "plan":
            return slots.plan ? markdown(slots.plan.markdown || "") : null;
          case "diff":
            return slots.diff ? diff(slots.diff.patch || "") : null;
          case "agent_icon": {
            if (!agent) return null;
            const img = el("img", "tpl-logo");
            img.src = `/agent/${encodeURIComponent(agent)}.svg`;
            img.alt = "";
            return img;
          }
          default:
            return null;
        }
      },
    };
  }

  function submit() {
    const box = boxes.input;
    const text = box.value.trim();
    if (!text) {
      if (state.busy) send({ t: "stop" });
      return;
    }
    send({ t: "say", text });
    box.value = "";
    grow(box);
    drawFoot();
    requestAnimationFrame(() => (scroller().scrollTop = scroller().scrollHeight));
  }

  function init() {
    let width = innerWidth;
    addEventListener("resize", () => {
      if (innerWidth === width || id == null) return;
      width = innerWidth;
      footKey = "";
      render(0);
    });
    boxes.input = textBox("tpl-input", 1, 12, "Ask anything");
    boxes.input.enterKeyHint = "enter";
    boxes.reply = textBox("tpl-reply", 1, 6, "");
    boxes.answer = textBox("tpl-answer", 1, 6, "Type your answer");
    // What is typed changes which buttons show (send or stop, deny or
    // "deny and send").
    boxes.input.addEventListener("input", drawFoot);
    boxes.reply.addEventListener("input", drawFoot);
    boxes.answer.addEventListener("input", () => {
      clearTimeout(answerTimer);
      answerTimer = setTimeout(flushAnswer, 250);
    });
    boxes.input.addEventListener("keydown", (e) => {
      if (enterSends(e)) {
        e.preventDefault();
        submit();
      }
    });
    boxes.reply.addEventListener("keydown", (e) => {
      if (enterSends(e)) {
        e.preventDefault();
        denyWithWords();
      } else if (e.key === "Escape" && boxes.reply.value) {
        boxes.reply.value = "";
        drawFoot();
      }
    });
    boxes.answer.addEventListener("keydown", (e) => {
      if (enterSends(e)) {
        e.preventDefault();
        flushAnswer();
        question({ confirm: true });
      }
    });
  }

  return { open, leave, onMessage, setRole, init, markdown, get id() { return id; }, get state() { return state; } };
})();
