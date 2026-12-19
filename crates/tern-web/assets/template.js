// The app's templates drawn in the page: the compiled templates the app
// writes for the web (tern-app/src/template/web.rs, served as /chat/look)
// turned into DOM the way the app's template engine (template/draw.rs)
// turns them into its elements. A node is a box, text, an icon, a list
// (`each`), a slot the code fills, a button or a ring; it takes its
// element's properties, then its own, then those of the states that hold.
// Behavior is the code's: `hooks.frame`, `hooks.button` and `hooks.slot`
// get the boxes, buttons and slots by name, as the app's code does.
// A node kind this can't draw is said in the console, never dropped silently.
"use strict";

const Tpl = (() => {
  let look = null;

  function setLook(l) {
    look = l;
    const root = document.documentElement.style;
    // gpui's sizes (h_8, text_sm, ...) are in rems: the UI font size.
    root.setProperty("--tpl-rem", `${l.fonts.size}px`);
    root.setProperty("--tpl-radius", `${l.fonts.radius}px`);
  }

  // A value the code gave, as the app reads it (template/mod.rs Value).
  const truthy = (v) => (typeof v === "boolean" ? v : typeof v === "number" ? v !== 0 : typeof v === "string" ? v !== "" : false);
  const text = (v) => (v == null ? "" : typeof v === "string" ? v : String(v));
  const num = (v) => (typeof v === "boolean" ? +v : typeof v === "number" ? v : parseFloat(v) || 0);

  // Name lookup: the scope's values, then the outer scopes' (an `each`
  // entry sees its list's owner), `index` and the literals.
  function getter(scope, outer) {
    return (name) => {
      if (name === "true") return true;
      if (name === "false") return false;
      if (name === "index") return scope.index;
      const own = scope.vars && scope.vars[name];
      if (own !== undefined && !Array.isArray(own)) return own;
      for (let i = outer.length - 1; i >= 0; i--) {
        const v = outer[i][name];
        if (v !== undefined && !Array.isArray(v)) return v;
      }
      return undefined;
    };
  }

  function holds(cond, get) {
    if (!cond) return true;
    return cond.some((all) =>
      all.every((t) => {
        if ("is" in t) return truthy(get(t.is)) === t.want;
        if ("text" in t) {
          const v = get(t.text);
          return (v !== undefined && text(v) === t.value) === t.want;
        }
        const v = get(t.cmp);
        const n = v === undefined ? 0 : num(v);
        switch (t.op) {
          case "==": return n === t.n;
          case "!=": return n !== t.n;
          case "<": return n < t.n;
          case "<=": return n <= t.n;
          case ">": return n > t.n;
          default: return n >= t.n;
        }
      }),
    );
  }

  function fill(parts, get) {
    return parts.map((p) => (typeof p === "string" ? p : text(get(p.v)))).join("");
  }

  // The properties a node draws with: its element's, its own, the values
  // the code fills in, and those of its states that hold (hover states
  // apart, by their group).
  function props(n, get) {
    const p = Object.assign({}, (n.element && look.elements[n.element]) || {}, n.style || {});
    const holes = (m, list) => {
      for (const [prop, name] of list || []) {
        const v = get(name);
        if (v !== undefined) m[prop] = typeof v === "boolean" ? +v : v;
      }
    };
    holes(p, n.holes);
    const hovers = new Map();
    for (const s of n.states || []) {
      if (!holds(s.when, get)) continue;
      if (s.hover == null) {
        Object.assign(p, s.props);
        holes(p, s.holes);
      } else {
        const m = hovers.get(s.hover) || {};
        Object.assign(m, s.props);
        holes(m, s.holes);
        hovers.set(s.hover, m);
      }
    }
    return { p, hovers };
  }

  const FONT = { ".SystemUIFont": "system-ui, -apple-system, sans-serif" };
  function family(f) {
    if (FONT[f]) return FONT[f];
    if (look && f === look.fonts.mono) return `"${f}", ui-monospace, SFMono-Regular, Menlo, monospace`;
    return `"${f}", system-ui, sans-serif`;
  }

  const SHADOW = {
    none: "none",
    sm: "0 1px 2px 0 rgba(0,0,0,.05)",
    md: "0 4px 6px -1px rgba(0,0,0,.1), 0 2px 4px -2px rgba(0,0,0,.1)",
    lg: "0 10px 15px -3px rgba(0,0,0,.1), 0 4px 6px -4px rgba(0,0,0,.1)",
    xl: "0 20px 25px -5px rgba(0,0,0,.1), 0 8px 10px -6px rgba(0,0,0,.1)",
  };

  const px = (v) => (v === "auto" ? "auto" : typeof v === "number" ? `${v}px` : null);

  // `p` on `el`, as style::El::apply sets an element's properties. For a
  // button, its colors go to the variables its look reads (`colors`).
  function apply(el, p, colors) {
    const s = el.style;
    if (p.visible === 0) s.display = "none";
    if (typeof p.grow === "number") {
      s.flex = `${Math.max(0, p.grow)} 1 0%`;
      s.minWidth = "0";
      s.minHeight = "0";
    }
    for (const [prop, css] of [["width", "width"], ["height", "height"], ["min_width", "minWidth"], ["min_height", "minHeight"], ["max_width", "maxWidth"], ["max_height", "maxHeight"]]) {
      const v = px(p[prop]);
      if (v) s[css] = v;
    }
    // General, then by axis, then by side: the most specific wins.
    const pick = (side, axis, all) => [p[side], p[axis], p[all]].find((v) => typeof v === "number");
    const sides = [["top", "y"], ["right", "x"], ["bottom", "y"], ["left", "x"]];
    for (const kind of ["padding", "margin"]) {
      for (const [side, axis] of sides) {
        const v = pick(`${kind}_${side}`, `${kind}_${axis}`, kind);
        if (v != null) s[kind + side[0].toUpperCase() + side.slice(1)] = `${v}px`;
      }
    }
    // gpui's borders are 0 wide unless given; CSS's are 3px once styled.
    const widths = sides.map(([side]) => [p[`border_${side}_width`], p.border_width].find((v) => typeof v === "number"));
    const bordered = widths.some((v) => v != null);
    if (bordered) {
      sides.forEach(([side], i) => (s[`border${side[0].toUpperCase() + side.slice(1)}Width`] = `${widths[i] || 0}px`));
      s.borderStyle = p.border_style === "dashed" ? "dashed" : "solid";
    }
    for (const [corner, css] of [["top_left", "borderTopLeftRadius"], ["top_right", "borderTopRightRadius"], ["bottom_right", "borderBottomRightRadius"], ["bottom_left", "borderBottomLeftRadius"]]) {
      const v = [p[`radius_${corner}`], p.radius].find((v) => typeof v === "number");
      if (v != null) s[css] = `${v}px`;
    }
    if (typeof p.gap === "number") s.gap = `${p.gap}px`;
    if (colors) {
      if (typeof p.border === "string") s.setProperty("--bd", p.border);
      if (typeof p.background === "string") s.setProperty("--bg", p.background);
      if (typeof p.text === "string") s.setProperty("--fg", p.text);
    } else {
      if (typeof p.border === "string") s.borderColor = p.border;
      if (typeof p.background === "string") s.backgroundColor = p.background;
      if (typeof p.text === "string") s.color = p.text;
    }
    if (typeof p.opacity === "number") s.opacity = String(Math.min(1, Math.max(0, p.opacity)));
    if (typeof p.font_size === "number") s.fontSize = `${p.font_size}px`;
    if (typeof p.font_weight === "number") s.fontWeight = String(p.font_weight);
    if (p.italic) s.fontStyle = "italic";
    if (p.line_through) s.textDecoration = "line-through";
    if (typeof p.line_height === "number") s.lineHeight = `${p.line_height}px`;
    if (typeof p.line_clamp === "number" && p.line_clamp >= 1) {
      el.dataset.clamp = String(Math.floor(p.line_clamp));
      s.whiteSpace = "pre-wrap";
    }
    if (typeof p.font_family === "string" && p.font_family) s.fontFamily = family(p.font_family);
    if (SHADOW[p.shadow]) s.boxShadow = SHADOW[p.shadow];
  }

  // Text as the element writes labels.
  function label(t, p) {
    switch (p.text_transform) {
      case "uppercase": return t.toUpperCase();
      case "lowercase": return t.toLowerCase();
      case "capitalize": return t.charAt(0).toUpperCase() + t.slice(1);
      default: return t;
    }
  }

  function iconEl(name, size) {
    if (name.includes("/")) {
      // An asset by its path (an agent's logo) keeps its own colors.
      const img = document.createElement("img");
      img.className = "tpl-logo";
      img.src = `/${name}`;
      return img;
    }
    const i = document.createElement("span");
    i.className = "tpl-icon";
    i.style.setProperty("--icon", `url("/icon/${encodeURIComponent(name)}.svg")`);
    if (size) i.style.width = i.style.height = size;
    return i;
  }

  // Each drawing: the hooks, the boxes that change under the pointer.
  function Drawer(hooks) {
    this.hooks = hooks || {};
    this.hovered = [];
  }

  Drawer.prototype.node = function (n, scope, outer, ctx) {
    const get = getter(scope, outer);
    if (!holds(n.when, get)) return null;
    const { p, hovers } = props(n, get);
    const kids = [];
    switch (n.kind) {
      case "slot": {
        const e = this.hooks.slot ? this.hooks.slot(n.slot, scope, get) : null;
        if (!e) return null;
        // A slot alone, with nothing a box would do, is what fills it.
        if (!n.element && !n.style && !n.layout && !n.grow && !n.fill && !n.position && !n.frame && !n.clip) return e;
        kids.push(e);
        break;
      }
      case "text": {
        const t = document.createTextNode(label(fill(n.text, get), p));
        if (n.shimmer && holds(n.shimmer, get)) {
          const sh = document.createElement("span");
          sh.className = "tpl-shimmer";
          sh.append(t);
          kids.push(sh);
        } else kids.push(t);
        break;
      }
      case "icon": {
        const name = fill(n.icon, get);
        if (!name) return null;
        const icon = iconEl(name);
        apply(icon, p);
        const bare = !n.fill && n.grow == null && n.shrink == null && !n.position && !n.overlay && !n.clip && !n.frame && !(n.states || []).length;
        if (bare) return icon;
        kids.push(icon);
        return this.boxed(n, {}, new Map(), kids, get, scope, ctx);
      }
      case "ring":
        kids.push(ring(parseFloat(fill(n.ring, get)), p));
        break;
      case "button":
        return this.button(n, p, get, scope);
      case "each": {
        const items = (scope.vars && scope.vars[n.each]) || [];
        const chain = outer.concat([scope.vars || {}]);
        items.forEach((vars, index) => {
          const e = this.node(n.item, { vars, index, row: scope.row }, chain, ctx);
          if (e) kids.push(e);
        });
        break;
      }
      case "box":
        break;
      default:
        console.warn(`template.js: can't draw a "${n.kind}" node`, n);
        return null;
    }
    const inner = n.wrap ? Object.assign({}, ctx, { trunc: false }) : n.truncate ? Object.assign({}, ctx, { trunc: true }) : ctx;
    for (const c of n.children || []) {
      const e = this.node(c, scope, outer, inner);
      if (e) kids.push(e);
    }
    return this.boxed(n, p, hovers, kids, get, scope, ctx);
  };

  Drawer.prototype.boxed = function (n, p, hovers, kids, get, scope, ctx) {
    const d = document.createElement("div");
    d.className = "tpl";
    const s = d.style;
    const layout = n.layout || "column";
    s.flexDirection = layout === "column" ? "column" : "row";
    if (layout === "wrap" || layout === "fit") s.flexWrap = "wrap";
    if (layout === "fit") s.overflow = "hidden";
    if (n.align) s.alignItems = { start: "flex-start", center: "center", end: "flex-end" }[n.align];
    if (n.justify) s.justifyContent = { center: "center", end: "flex-end", between: "space-between", around: "space-around" }[n.justify];
    if (n.fill) {
      s.width = "100%";
      s.height = "100%";
    }
    if (n.grow != null) {
      s.flex = `${n.grow} 1 0%`;
      s.minWidth = "0";
      s.minHeight = "0";
    }
    if (n.shrink != null) s.flexShrink = String(n.shrink);
    if (n.position) {
      s.position = "absolute";
      ["top", "right", "bottom", "left"].forEach((edge, i) => {
        const v = n.position[i];
        if (v == null) return;
        s[edge] = `${typeof v === "number" ? v : num(get(v.v))}px`;
      });
    }
    if (n.clip || n.truncate) s.overflow = "hidden";
    if (n.truncate) {
      s.minWidth = "0";
      s.whiteSpace = "nowrap";
    }
    if (n.wrap) s.whiteSpace = "pre-wrap";
    if (n.nowrap) {
      s.whiteSpace = "nowrap";
      s.minWidth = "auto";
    }
    if (n.z) s.zIndex = String(n.z);
    if (n.overlay) s.zIndex = String(1000 + (n.z || 0));
    apply(d, p);
    // Text under a box that truncates is cut with an ellipsis (gpui's text
    // style passes down; CSS's ellipsis is the text's own box's).
    if (n.kind === "text" && (ctx.trunc || n.truncate || d.dataset.clamp)) d.classList.add(d.dataset.clamp ? "tpl-clamp" : "tpl-trunc");
    if (d.dataset.clamp) d.style.setProperty("--clamp", d.dataset.clamp);
    if (n.group) d.dataset.group = n.group;
    for (const k of kids) d.append(k);
    if (hovers.size) this.hovered.push({ el: d, base: p, hovers });
    if (n.frame && this.hooks.frame) this.hooks.frame(n.frame, d, scope, get);
    return d;
  };

  // Button `n`, as the app's draw.rs makes it with gpui-kit's Button.
  Drawer.prototype.button = function (n, p, get, scope) {
    const b = n.button;
    if (b.switch) {
      const sw = document.createElement("input");
      sw.type = "checkbox";
      sw.className = "tpl-switch";
      sw.checked = holds(b.selected, get) && !!b.selected;
      sw.disabled = !!b.disabled && holds(b.disabled, get);
      if (b.tooltip) sw.title = fill(b.tooltip, get);
      if (this.hooks.button) this.hooks.button(b.frame, sw, scope, get);
      return sw;
    }
    if (b.checkbox) {
      // As gpui-kit's Checkbox: the box, then its label.
      const row = document.createElement("label");
      row.className = "tpl-checkbox";
      const box = document.createElement("input");
      box.type = "checkbox";
      box.checked = !!b.selected && holds(b.selected, get);
      box.disabled = !!b.disabled && holds(b.disabled, get);
      row.append(box);
      if (b.label) {
        const w = document.createElement("span");
        w.textContent = fill(b.label, get);
        row.append(w);
      }
      if (b.tooltip) row.title = fill(b.tooltip, get);
      if (this.hooks.button) this.hooks.button(b.frame, box, scope, get);
      return row;
    }
    const el = document.createElement("button");
    el.type = "button";
    el.className = `tpl-btn tpl-${b.variant} tpl-${b.size}`;
    const colors = look.buttons[b.variant] || look.buttons.ghost;
    const selected = !!b.selected && holds(b.selected, get);
    const disabled = !!b.disabled && holds(b.disabled, get);
    const c = disabled ? colors.disabled : selected ? colors.selected : colors.normal;
    const s = el.style;
    s.setProperty("--bg", c.bg);
    s.setProperty("--fg", c.fg);
    s.setProperty("--bd", c.border);
    s.setProperty("--bg-h", selected || disabled ? c.bg : colors.hover.bg);
    s.setProperty("--fg-h", selected || disabled ? c.fg : colors.hover.fg);
    s.setProperty("--bg-a", selected || disabled ? c.bg : colors.active.bg);
    if (b.variant === "secondary" || b.variant === "outline") el.classList.add("tpl-bordered");
    const words = b.label ? fill(b.label, get) : "";
    const hint = b.hint ? fill(b.hint, get) : "";
    if (!words && !hint) el.classList.add("tpl-icon-only");
    if (disabled) el.disabled = true;
    if (selected) el.classList.add("tpl-selected");
    const icon = b.icon ? fill(b.icon, get) : "";
    if (b.loading && holds(b.loading, get)) {
      const spin = iconEl("loader-circle", null);
      spin.classList.add("tpl-spin");
      el.append(spin);
    } else if (icon) el.append(iconEl(icon, null));
    if (words) {
      const w = document.createElement("span");
      w.className = "tpl-label";
      w.textContent = label(words, p);
      el.append(w);
    }
    if (hint) {
      const h = document.createElement("span");
      h.className = "tpl-hint";
      h.textContent = hint;
      el.append(h);
    }
    if (b.tooltip) el.title = fill(b.tooltip, get);
    apply(el, p, true);
    if (this.hooks.button) this.hooks.button(b.frame, el, scope, get);
    return el;
  };

  // A ring `full` percent full: an arc clockwise from the top over its track.
  function ring(full, p) {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("viewBox", "0 0 20 20");
    svg.setAttribute("class", "tpl-ring");
    const w = typeof p.stroke_width === "number" ? p.stroke_width : 2;
    const r = 10 - w / 2;
    const circle = (color, dash) => {
      const c = document.createElementNS(ns, "circle");
      c.setAttribute("cx", "10");
      c.setAttribute("cy", "10");
      c.setAttribute("r", String(r));
      c.setAttribute("fill", "none");
      c.setAttribute("stroke", color);
      c.setAttribute("stroke-width", String(w));
      if (dash) c.setAttribute("stroke-dasharray", dash);
      return c;
    };
    const around = 2 * Math.PI * r;
    const empty = !(full > 0);
    svg.append(circle(p.track || "currentColor", empty ? "2 2" : null));
    if (!empty) {
      const arc = circle(p.text || "currentColor", `${(Math.min(full, 100) / 100) * around} ${around}`);
      arc.setAttribute("transform", "rotate(-90 10 10)");
      svg.append(arc);
    }
    return svg;
  }

  // What changes under the pointer: a box's own hover states, and those of
  // the group it is in.
  Drawer.prototype.wire = function () {
    for (const h of this.hovered) {
      for (const [group, m] of h.hovers) {
        const over = group ? h.el.closest(`[data-group="${CSS.escape(group)}"]`) : h.el;
        if (!over) continue;
        const restyle = (on) => {
          h.el.removeAttribute("style");
          h.el.style.cssText = h.el.dataset.base;
          if (on) apply(h.el, m);
        };
        h.el.dataset.base = h.el.style.cssText;
        over.addEventListener("pointerenter", () => restyle(true));
        over.addEventListener("pointerleave", () => restyle(false));
      }
    }
  };

  // Template `name` drawn with `scope` ({vars, slots}), or null when it
  // isn't there or doesn't show.
  function render(name, scope, hooks) {
    const t = look && look.templates[name];
    if (!t) {
      console.warn(`template.js: no template "${name}"`);
      return null;
    }
    const d = new Drawer(hooks);
    const e = d.node(t, scope, [], { trunc: false });
    if (e) {
      // The group boxes are its parents: find them once it is whole.
      const holder = document.createElement("div");
      holder.append(e);
      d.wire();
      holder.removeChild(e);
    }
    return e;
  }

  // The node of `n` (and its children, its list's item) that is frame `frame`.
  function framed(n, frame) {
    if (!n) return null;
    if (n.frame === frame) return n;
    for (const c of n.children || []) {
      const f = framed(c, frame);
      if (f) return f;
    }
    return framed(n.item, frame);
  }

  // The part of template `name` that is frame `frame` (the chat's `foot`),
  // drawn alone with `scope`, as `render` draws a whole template.
  function renderFrame(name, frame, scope, hooks) {
    const t = look && look.templates[name];
    const n = framed(t, frame);
    if (!n) {
      console.warn(`template.js: no frame "${frame}" in template "${name}"`);
      return null;
    }
    const d = new Drawer(hooks);
    const e = d.node(n, scope, [], { trunc: false });
    if (e) {
      const holder = document.createElement("div");
      holder.append(e);
      d.wire();
      holder.removeChild(e);
    }
    return e;
  }

  return { setLook, render, renderFrame, icon: iconEl, get look() { return look; } };
})();
