// Damage Numbers' window (damage-numbers.html, damage_numbers.rs): the
// backend's `damage-hits` batches (your hits and your summons') drawn as
// numbers that pop up and drift along an arc or a column, or one at a time
// in place, with the skill's icon and hit labels. Options from the setting
// damageNumbersOptions.js names; decisions from damageNumbersCore.js.
(() => {
  const O = window.damageNumbersOptions;
  const C = window.damageNumbersCore;
  const tauri = window.__TAURI__;
  const invoke = tauri?.core?.invoke;
  const listen = tauri?.event?.listen;
  const body = document.body;
  const dpsEl = document.querySelector(".dps");
  const i18n = window.i18n;
  const t = (key, fallback) => i18n?.t?.(key, fallback) ?? fallback;

  let o = O.normalize(null);
  const tiers = new C.Tiers();
  const release = new C.Release(3);
  // The incoming side's own (hits and heals on you): ranked and paced apart.
  const tiersIn = new C.Tiers();
  const releaseIn = new C.Release(3);
  const tiersFor = (entry) => (entry.incoming ? tiersIn : tiers);
  const releaseFor = (entry) => (entry.incoming ? releaseIn : release);
  // Two sides: yours on `side`, those on you mirrored on the other.
  const twoSides = () => o.incoming && o.style !== "single";
  const mirrored = (side) => (side === "left" ? "right" : "left");
  // The options a number moves by: the incoming side's arc bulges the other way.
  const laneOf = (entry) => (entry?.incoming ? { ...o, side: mirrored(o.side) } : o);
  // Hits gathered for the merge window or a DoT's summary (Hold).
  const hold = new C.Hold();
  let single = null; // { el, family, at } in single mode
  const seen = new Map(); // family -> last seen (ms), for Settings' list
  let seenDirty = false;
  // Your damage since your first hit after a pause, for the DPS line.
  const dps = { first: 0, last: 0, total: 0 };
  const DPS_PAUSE_MS = 8000;

  const reduceMotion = () => o.effects === "off";
  const EASE = C.cubicBezier(0.3, 0.55, 0.4, 1);
  // An animation's timing at the chosen frame rate: its time in steps, so
  // the page draws at most `fps` times a second while numbers move.
  const timing = (ms) => ({ duration: ms, easing: `steps(${C.stepsFor(ms, Number(o.fps) || 30)}, end)` });

  // ---- options ----------------------------------------------------------

  const apply = () => {
    const root = document.documentElement.style;
    body.style.setProperty("--dn-color", o.color);
    body.style.setProperty("--dn-crit", o.critColor);
    body.style.setProperty("--dn-big", o.bigCritColor);
    body.style.setProperty("--dn-back", o.backColor);
    body.style.setProperty("--dn-front", o.frontColor);
    body.style.setProperty("--dn-in", o.incomingColor);
    body.style.setProperty("--dn-icon", `${Math.round(o.size * 1.35)}px`);
    body.style.setProperty("--dn-tag", `${Math.max(10, Math.round(o.size * 0.58))}px`);
    root.setProperty("--dn-font", O.FONTS[o.font] || O.FONTS.meter);
    if (o.critFont !== "same" && O.FONTS[o.critFont]) root.setProperty("--dn-crit-font", O.FONTS[o.critFont]);
    else root.removeProperty("--dn-crit-font");
    body.style.setProperty("--dn-opacity", String(o.opacity / 100));
    for (const look of O.CHOICES.look) body.classList.toggle(`look-${look}`, o.look === look);
    body.classList.toggle("outline", !!o.outline);
    body.classList.toggle("outlineThick", !!o.outline && o.outlineWeight === "thick");
    body.classList.toggle("shadow", !!o.shadow);
    body.classList.toggle("showDps", !!o.dps);
    if (o.style === "single" && single === null) release.clear();
    if (!twoSides()) releaseIn.clear();
    fit();
  };

  // The window's size for these options: room for the biggest number with
  // its icon, along its whole path.
  const size = () => {
    const big = (o.size * o.bigCritSize) / 100;
    const text = Math.max(big * 4.4 + (o.icon ? o.size * 1.6 : 0), o.size * 0.58 * 24 + (o.name ? o.size * 4 : 0));
    const top = o.dps ? 26 : 8;
    if (o.style === "single") return { width: Math.ceil(text + 40), height: Math.ceil(top + big * 2.6 + 24) };
    const curve = o.style === "arc" ? o.curve : 0;
    const lane = text + curve + 40;
    // Both sides: a lane each, and whatever the gap between them adds to
    // the 32 px they always had.
    return { width: Math.ceil(twoSides() ? lane * 2 + Math.max(0, o.gap - 32) : lane), height: Math.ceil(top + o.distance + big * 2.4 + 16) };
  };

  // Where the numbers start in a window of size `s`, the point kept still on
  // screen as the window is resized: both sides' middle (or single's), else
  // the edge an arc starts from.
  const anchorIn = (s) => {
    const top = o.dps ? 26 : 8;
    if (o.style === "single") return { x: s.width / 2, y: s.height / 2 };
    if (twoSides()) return { x: s.width / 2, y: top };
    return { x: o.side === "left" ? s.width : 0, y: top };
  };

  // The window sized for the options. It was resized by its top left corner,
  // so the arcs moved with every option that widened it (skill names, icons,
  // size): the meter moves it back by what their start moved (`shift`).
  let lastFit = "";
  let lastAnchor = null;
  const fit = () => {
    const s = size();
    const key = `${s.width}x${s.height}`;
    const anchor = anchorIn(s);
    // Only a new size moves it: a side or style picked at the same size
    // moves the numbers in the window, as asked.
    const shift = lastAnchor && key !== lastFit ? { x: lastAnchor.x - anchor.x, y: lastAnchor.y - anchor.y } : { x: 0, y: 0 };
    lastAnchor = anchor;
    drawGuides();
    if (key === lastFit) return;
    lastFit = key;
    invoke?.("damage_numbers_fit", { width: s.width, height: s.height, shiftX: shift.x, shiftY: shift.y }).catch(() => {});
  };

  // While the layout is edited: each side's path and where it starts, so
  // the window can be placed by them, not by a guess at its middle.
  const SVG = "http://www.w3.org/2000/svg";
  const guides = document.createElementNS(SVG, "svg");
  guides.classList.add("guides");
  body.appendChild(guides);
  // In the window's own size, as the numbers start by it (`origin`); drawn
  // again as the window takes its new size.
  const drawGuides = () => {
    const s = { width: window.innerWidth || size().width, height: window.innerHeight || size().height };
    guides.setAttribute("viewBox", `0 0 ${s.width} ${s.height}`);
    guides.replaceChildren();
    const add = (tag, attrs) => {
      const node = document.createElementNS(SVG, tag);
      for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
      guides.appendChild(node);
    };
    const sides = twoSides() ? [{}, { incoming: true }] : [{}];
    for (const entry of sides) {
      const lane = laneOf(entry);
      const at = origin(entry, s);
      const cls = entry.incoming ? "guide in" : "guide";
      if (o.style === "single") {
        add("line", { x1: at.x - 14, y1: at.y, x2: at.x + 14, y2: at.y, class: cls });
        add("line", { x1: at.x, y1: at.y - 14, x2: at.x, y2: at.y + 14, class: cls });
        continue;
      }
      const points = [];
      for (let i = 0; i <= 24; i++) {
        const p = C.pathAt(i / 24, lane, entry);
        points.push(`${(at.x + p.x).toFixed(1)},${(at.y + p.y).toFixed(1)}`);
      }
      add("polyline", { points: points.join(" "), class: cls });
      add("circle", { cx: at.x, cy: at.y, r: 4, class: `${cls} start` });
    }
  };

  // Where a number starts: arc and column from the top, on the side away
  // from where an arc bulges; single in the middle.
  // With both sides, each starts by the middle and bulges outward: yours
  // to `side`, those on you to the other.
  const origin = (entry, sized) => {
    const s = sized || { width: window.innerWidth || size().width, height: window.innerHeight || size().height };
    const top = o.dps ? 26 : 8;
    if (o.style === "single") return { x: s.width / 2, y: s.height / 2, center: true };
    const right = laneOf(entry).side !== "left";
    const pad = 16;
    // Half the gap between the arcs on each side of the middle.
    if (twoSides()) return { x: s.width / 2 + (right ? o.gap / 2 : -o.gap / 2), y: top, alignRight: !right };
    return { x: right ? pad : s.width - pad, y: top, alignRight: !right };
  };

  // ---- building a number --------------------------------------------------

  // Back and front attacks first (as `position` shows them: a badge with
  // "mark"), then the other hit labels.
  const POSITION_TEXT = { back: "Back", front: "Front" };
  const tagsOf = (entry, tier) => {
    const mark = o.position === "mark" ? " mark" : "";
    const out = C.positionsOf(entry, o).map((p) => [p + mark, t(`damageNumbers.tags.${p}`, POSITION_TEXT[p])]);
    if (!o.tags) return out;
    if (entry.crit) out.push(["crit", t("damageNumbers.tags.crit", "Crit")]);
    if (entry.double) out.push(["double", t("damageNumbers.tags.double", "Double hit")]);
    if (entry.perfect) out.push(["perfect", t("damageNumbers.tags.perfect", "Perfect")]);
    // The hits a number adds up, and how many of them crit (MSBT's
    // "[N Hits, M Crits]").
    if (entry.hits > 1) {
      const crits = entry.crits > 0 ? ` · ${t("damageNumbers.tags.crits", "{n} crit").replace("{n}", entry.crits)}` : "";
      out.push(["count", `×${entry.hits}${crits}`]);
    }
    return out;
  };

  const skillName = (family) => i18n?.getSkillName?.(family, "") || "";

  const build = (entry, tier, fontPx, at) => {
    const el = document.createElement("div");
    el.className = `dn tier-${tier}${entry.dot ? " dot" : ""}${entry.incoming ? " incoming" : ""}${entry.miss ? " miss" : ""}${at.alignRight ? " alignRight" : ""}`;
    // "mark": the icon edged in the back (or front) attack's colour too.
    if (o.position === "mark") for (const p of C.positionsOf(entry, o)) el.classList.add(`pos-${p}`);
    el.style.fontSize = `${fontPx.toFixed(1)}px`;
    const face = document.createElement("div");
    face.className = "face";
    if (tier === "big" && o.look === "ink") {
      const burst = document.createElement("div");
      burst.className = "burst";
      face.appendChild(burst);
    }
    const value = document.createElement("span");
    value.className = "value";
    value.textContent = entry.miss
      ? t("damageNumbers.tags.miss", "Miss")
      : (entry.heal ? "+" : entry.incoming ? "-" : "") + O.formatDamage(entry.damage, o.numbers, o.decimals) + (tier === "big" && o.look === "ink" ? "!" : "");
    face.appendChild(value);
    // A monster's skill or a potion has no icon: only a player's skill's.
    const playerSkill = entry.family >= 11e6 && entry.family < 20e6;
    if (o.icon && ((!entry.incoming && !entry.item) || playerSkill)) {
      const img = document.createElement("img");
      img.className = "icon";
      img.alt = "";
      img.referrerPolicy = "no-referrer";
      img.addEventListener("error", () => window.skillIcons?.handleImgError?.(img));
      window.skillIcons?.applyIconToImage?.(img, { code: entry.family });
      // Before the number where chosen, or where numbers line up on the
      // right ("auto").
      const iconFirst = o.iconSide === "left" || (o.iconSide === "auto" && at.alignRight);
      if (iconFirst) {
        img.style.gridColumn = "1";
        value.style.gridColumn = "2";
      }
      face.appendChild(img);
    }
    const line = document.createElement("div");
    line.className = "line";
    if (o.name && ((!entry.incoming && !entry.item) || playerSkill)) {
      const name = skillName(entry.family);
      if (name) {
        const n = document.createElement("span");
        n.className = "name";
        n.textContent = name;
        line.appendChild(n);
      }
    }
    for (const [cls, text] of tagsOf(entry, tier)) {
      const span = document.createElement("span");
      span.className = `tag ${cls}`;
      span.textContent = text;
      line.appendChild(span);
    }
    face.appendChild(line);
    el.appendChild(face);
    return { el, face, value, line };
  };

  // The face's entrance: a pop sized by tier, smaller with "subtle"; a big
  // crit shakes and flashes with "full".
  const popScale = (tier) => {
    if (reduceMotion()) return 1;
    if (tier === "big") return o.effects === "subtle" ? 1.6 : 2.6;
    return o.effects === "subtle" ? 1.3 : 1.7;
  };

  const pop = (parts, tier) => {
    if (reduceMotion()) return;
    const subtle = o.effects === "subtle";
    if (tier === "big") {
      const k = [popScale(tier), subtle ? 0.95 : 0.88, 1];
      const frames = [
        { transform: `scale(${k[0]})`, offset: 0 },
        { transform: `scale(${k[1]})`, offset: 0.45 },
        { transform: "scale(1) translateX(-3px)", offset: 0.6 },
        { transform: "scale(1) translateX(3px)", offset: 0.75 },
        { transform: "scale(1) translateX(-2px)", offset: 0.88 },
        { transform: `scale(${k[2]})`, offset: 1 },
      ];
      parts.face.animate(frames, timing(subtle ? 300 : 460));
      if (!subtle) {
        const flash = document.createElement("div");
        flash.className = "flash";
        parts.face.appendChild(flash);
        flash.animate([{ transform: "scale(0.3)", opacity: 0.95 }, { transform: "scale(1.8)", opacity: 0 }],
          { ...timing(520), fill: "forwards" });
      }
      return;
    }
    if (tier === "crit") {
      const from = popScale(tier);
      parts.face.animate([{ transform: `scale(${from})` }, { transform: "scale(0.92)", offset: 0.65 }, { transform: "scale(1)" }],
        timing(240));
      return;
    }
    parts.face.animate([{ transform: `scale(${subtle ? 0.8 : 0.55})` }, { transform: "scale(1)" }], timing(140));
  };

  // ---- showing ------------------------------------------------------------

  const stickySpots = [{ next: 0, items: [] }, { next: 0, items: [] }];
  const laneIndex = (entry) => entry.incoming ? 1 : 0;

  const transformAt = (at, x, y) =>
    `translate(${x.toFixed(1)}px, ${y.toFixed(1)}px)${at.alignRight ? " translateX(-100%)" : ""}`;

  const intersects = (a, b) =>
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;

  const placeSticky = (item, replace) => {
    const { entry, el, tier, scale, fullEffects } = item;
    const index = laneIndex(entry);
    const spots = stickySpots[index];
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    const at = origin(entry, viewport);
    el.classList.toggle("alignRight", !!at.alignRight);
    const p = C.pathAt(0.12, laneOf(entry), entry);
    const rect = el.getBoundingClientRect();
    const { width, height } = rect;
    const font = parseFloat(el.style.fontSize);
    const ink = tier === "big" && el.querySelector(".burst") ? 0.35 * font * scale : 0;
    const flash = fullEffects && tier === "big" ? 1.9 * font : 0;
    const topPad = Math.max((scale - 1) * height / 2 + ink, flash - height * 0.4);
    const bottomPad = Math.max((scale - 1) * height / 2 + ink, flash - height * 0.6);
    const shake = fullEffects && tier === "big" ? 3 : 0;
    const near = Math.max(ink, flash - width / 2, shake);
    const far = Math.max((scale - 1) * width + ink, flash - width / 2, shake);
    const leftPad = at.alignRight ? far : near;
    const rightPad = at.alignRight ? near : far;
    const anchor = at.alignRight ? width : 0;
    const minX = leftPad + anchor;
    const maxX = viewport.width - width - rightPad + anchor;
    if (minX > maxX) return false;
    const x = Math.min(maxX, Math.max(minX, at.x + p.x));
    const step = (o.size * o.critSize) / 100 * 1.7;
    const lastY = viewport.height - height - bottomPad;
    // A path that starts low (especially Rise) can still use the room above it.
    const y = Math.max(topPad, Math.min(at.y + p.y, lastY - (o.stickySlots - 1) * step));
    const capacity = Math.min(o.stickySlots, 1 + Math.floor((lastY - y) / step));
    if (capacity < 1) return false;

    // Keep the old anchor when it fits. Nearby lanes reserve the full pop
    // envelope, while crits on the same lane use the original vertical pitch.
    for (let offset = 0; offset < capacity; offset++) {
      const slot = (spots.next + offset) % capacity;
      const old = spots.items[slot];
      if (old && !replace) continue;
      const top = y + slot * step;
      const left = x - anchor;
      const bounds = { left, right: left + width, top, bottom: top + height };
      const envelope = {
        left: bounds.left - leftPad, right: bounds.right + rightPad,
        top: bounds.top - topPad, bottom: bounds.bottom + bottomPad,
      };
      if (spots.items.some(other => other !== old && intersects(bounds, other.bounds))
        || stickySpots[1 - index].items.some(other => intersects(envelope, other.envelope))) continue;

      if (old) {
        clearTimeout(old.timer);
        for (const animation of old.el.getAnimations({ subtree: true })) animation.cancel();
        finish(old.el);
      }
      el.style.transform = transformAt(at, x, top);
      Object.assign(item, { bounds, envelope });
      spots.items[slot] = item;
      spots.next = (slot + 1) % capacity;
      return true;
    }
    return false;
  };

  const startOnPath = ({ entry, tier }) => {
    const parts = build(entry, tier, tiersFor(entry).sizeOf(entry, tier, o), origin(entry));
    body.appendChild(parts.el);
    const life = o.duration * 1000 * (tier === "big" ? 1.3 : 1);
    if (o.sticky && (tier === "crit" || tier === "big")) {
      const auto = o.stickyDuration === "auto";
      const stickyLife = auto ? life : o.stickyDuration * 1000;
      const item = { entry, tier, el: parts.el, scale: popScale(tier),
        fullEffects: o.effects === "full", expires: performance.now() + stickyLife };
      if (placeSticky(item, auto)) {
        if (reduceMotion()) {
          item.timer = setTimeout(() => finish(item.el), stickyLife);
        } else {
          item.animation = item.el.animate([{ opacity: 1, offset: 0 }, { opacity: 1, offset: 0.75 }, { opacity: 0, offset: 1 }],
            { ...timing(stickyLife), fill: "forwards" });
          item.animation.onfinish = () => finish(item.el);
          pop(parts, tier);
        }
        return;
      }
    }
    moveOnPath(parts.el, entry, life);
    pop(parts, tier);
  };

  const moveOnPath = (el, entry, life, opacity = 1) => {
    const at = origin(entry);
    const lane = laneOf(entry);
    el.classList.toggle("alignRight", !!at.alignRight);
    const place = (p) => transformAt(at, at.x + p.x, at.y + p.y);
    el.style.transform = "";
    if (reduceMotion()) {
      // Still: each number at a resting point along the path, in turn.
      const slot = (startOnPath.slot = ((startOnPath.slot || 0) + 1) % o.count);
      el.style.transform = place(C.pathAt((slot + 0.5) / o.count, lane, entry));
      setTimeout(() => finish(el), life);
      return;
    }
    // The motion eased ahead of time, keyframes at even times, then stepped:
    // one change per frame of the chosen rate, nothing drawn in between.
    const steps = 24;
    const frames = [];
    for (let i = 0; i <= steps; i++) {
      const k = i / steps;
      frames.push({ transform: place(C.pathAt(EASE(k), lane, entry)), opacity: opacity * (k <= 0.7 ? 1 : 1 - (k - 0.7) / 0.3), offset: k });
    }
    const anim = el.animate(frames, { ...timing(life), fill: "forwards" });
    anim.onfinish = () => finish(el);
  };

  const reflowSticky = () => {
    const active = stickySpots.flatMap(({ items }) => items.filter(Boolean));
    for (const spots of stickySpots) {
      spots.items = [];
      spots.next = 0;
    }
    for (const item of active) {
      if (placeSticky(item, false)) continue;
      const opacity = Number(getComputedStyle(item.el).opacity);
      const remaining = item.expires - performance.now();
      clearTimeout(item.timer);
      item.animation?.cancel();
      if (remaining > 0) moveOnPath(item.el, item.entry, remaining, opacity);
      else finish(item.el);
    }
  };

  const finish = (el) => {
    for (const { items } of stickySpots) {
      const slot = items.findIndex(item => item?.el === el);
      if (slot !== -1) delete items[slot];
    }
    el.remove();
  };

  // Single: one number in the middle; the same skill within 120 ms adds to
  // it; another replaces it unless it came within 50 ms and ranks lower.
  const RANK = { heal: 0, normal: 0, crit: 1, big: 2 };
  const showSingle = (entry, tier, now) => {
    if (single && single.family === entry.family && single.entry.miss === entry.miss && now - single.at <= 120) {
      single.entry.damage += entry.damage;
      single.entry.hits += entry.hits;
      single.entry.crit ||= entry.crit;
      single.entry.back ||= entry.back;
      single.entry.front ||= entry.front;
      single.entry.perfect ||= entry.perfect;
      single.entry.double ||= entry.double;
      if (RANK[tier] > RANK[single.tier]) single.tier = tier;
      replaceSingle(single.entry, single.tier, now, true);
      return;
    }
    if (single && now - single.at < 50 && (RANK[tier] < RANK[single.tier] || (entry.miss && !single.entry.miss))) return;
    replaceSingle({ ...entry }, tier, now, false);
  };

  const replaceSingle = (entry, tier, now, merged) => {
    if (single?.el) {
      const old = single.el;
      clearTimeout(single.timer);
      if (reduceMotion()) finish(old);
      else old.animate([{ opacity: 1, transform: old.style.transform }, { opacity: 0, transform: `${old.style.transform} scale(1.2)` }],
        { duration: 120, fill: "forwards" }).onfinish = () => finish(old);
    }
    const at = origin(entry);
    const parts = build(entry, tier, tiers.sizeOf(entry, tier, o), at);
    parts.el.style.transform = `translate(${at.x}px, ${at.y}px) translate(-50%, -50%)`;
    body.appendChild(parts.el);
    if (!merged) pop(parts, tier);
    const life = o.duration * 1000 * (tier === "big" ? 1.3 : 1);
    const timer = setTimeout(() => {
      if (reduceMotion()) finish(parts.el);
      else parts.el.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 400, fill: "forwards" }).onfinish = () => finish(parts.el);
      if (single?.el === parts.el) single = null;
    }, life);
    single = { el: parts.el, family: entry.family, entry, tier, at: now, timer };
  };

  const noteDps = (entry, now) => {
    if (!o.dps) return;
    if (!dps.first || now - dps.last > DPS_PAUSE_MS) {
      dps.first = now;
      dps.total = 0;
    }
    dps.last = now;
    dps.total += entry.damage;
  };

  const drawDps = () => {
    if (!o.dps) return;
    const now = performance.now();
    if (!dps.first || now - dps.last > DPS_PAUSE_MS) {
      dpsEl.textContent = "";
      return;
    }
    const secs = Math.max(1, (dps.last - dps.first) / 1000);
    const text = `${t("damageNumbers.dps", "DPS")} ${O.formatDamage(dps.total / secs, "short", o.decimals)}`;
    if (dpsEl.textContent !== text) dpsEl.textContent = text;
  };

  // `sample`: Preview's or the layout editor's made-up hits, which are no
  // skill of yours: not noted as used (they once were, and the list then
  // named another class's skills).
  const take = (hits, sample = false) => {
    const now = performance.now();
    for (const entry of C.entriesOf(hits, o)) {
      if (!sample && !entry.incoming && !entry.item) {
        if (!seen.has(entry.family)) seenDirty = true;
        seen.set(entry.family, Date.now());
      }
      if (!entry.incoming && !entry.miss) noteDps(entry, now);
      const ready = hold.offer(entry, now, o);
      if (ready) show(ready, now);
    }
    wake();
    holdLater();
  };

  // An entry shown, as its tier says: unless below the amounts to show
  // (minDamage, minHeal), which still count towards the big-crit ranking.
  const show = (entry, now) => {
    const ranks = tiersFor(entry);
    const tier = entry.heal ? "heal" : entry.crit && !entry.dot ? ranks.tierOf(entry, o) : "normal";
    ranks.note(entry);
    if (!C.passes(entry, o)) return;
    if (o.style === "single") showSingle(entry, tier, now);
    else {
      const item = releaseFor(entry).offer({ entry, tier }, now, o);
      if (item) startOnPath(item);
    }
  };

  // Held entries shown as their time comes.
  let holdTimer = null;
  const holdLater = () => {
    if (holdTimer) return;
    const at = hold.nextAt();
    if (at === null) return;
    holdTimer = setTimeout(() => {
      holdTimer = null;
      const now = performance.now();
      for (const entry of hold.due(now)) show(entry, now);
      wake();
      holdLater();
    }, Math.max(0, at - performance.now()));
  };

  // Waiting numbers start as their turn comes.
  // Only while numbers wait their turn: idle, the page asks for no frames.
  let ticking = false;
  const tick = () => {
    if (o.style !== "single") {
      for (const r of [release, releaseIn]) {
        const item = r.next(performance.now(), o);
        if (item) startOnPath(item);
      }
    }
    if ((release.queue.length || releaseIn.queue.length) && o.style !== "single") requestAnimationFrame(tick);
    else ticking = false;
  };
  const wake = () => {
    if (ticking || !(release.queue.length || releaseIn.queue.length)) return;
    ticking = true;
    requestAnimationFrame(tick);
  };
  // The DPS line, twice a second (not every frame).
  setInterval(drawDps, 500);

  // ---- skills seen, for Settings' list -------------------------------------

  const saveSeen = () => {
    if (!seenDirty) return;
    seenDirty = false;
    try {
      const old = JSON.parse(localStorage.getItem(O.SEEN_KEY) || "[]");
      const all = new Map(Array.isArray(old) ? old.filter((x) => Array.isArray(x)) : []);
      for (const [family, at] of seen) all.set(family, at);
      const newest = [...all].sort((a, b) => b[1] - a[1]).slice(0, 120);
      localStorage.setItem(O.SEEN_KEY, JSON.stringify(newest));
    } catch {
      // storage full or off: the list is only a help
    }
  };
  setInterval(saveSeen, 5000);

  // ---- sample hits: placing it (layout editing) and Settings' Preview ------

  // The sample hits' skills: your class's skills (from the skill names; the
  // class the meter knows, else the one most of the skills seen belong to,
  // else Cleric) with any you've used, so a preview shows a spread of icons.
  let demoPool = null;
  let demoHealPool = [];
  const demoHeals = () => demoHealPool;
  const buildDemoPool = async () => {
    let prefix = null;
    try {
      prefix = await invoke?.("damage_numbers_class");
    } catch {
      prefix = null;
    }
    if (!(prefix >= 11 && prefix <= 19)) {
      const counts = new Map();
      for (const f of seen.keys()) {
        const p = Math.floor(f / 1e6);
        if (p >= 11 && p <= 19) counts.set(p, (counts.get(p) || 0) + 1);
      }
      prefix = [...counts].sort((a, b) => b[1] - a[1])[0]?.[0] ?? 17;
    }
    let names = {};
    try {
      names = JSON.parse(window.javaBridge.readResource("/i18n/skills/en.json") || "{}");
    } catch {
      names = {};
    }
    // Your class's skills that deal damage (DAMAGE_FAMILIES); never a heal, a
    // buff or a summon. A class with none listed takes the skills you've used
    // and its listed skills that heal nothing.
    const isClass = (f) => Math.floor(f / 1e6) === prefix;
    const pool = new Set([...O.DAMAGE_FAMILIES].filter(isClass));
    if (!pool.size) {
      // No list for the class: what you've hit with, then its skills.
      for (const f of seen.keys()) if (isClass(f) && !O.HEAL_FAMILIES.has(f)) pool.add(f);
      for (const code of Object.keys(names)) {
        const c = Number(code);
        if (c % 10000 === 0 && isClass(c) && Math.floor(c / 10000) % 100 < 70 && !O.HEAL_FAMILIES.has(c)) pool.add(c);
      }
    }
    demoHealPool = [...O.HEAL_FAMILIES].filter((f) => Math.floor(f / 1e6) === prefix);
    demoPool = pool.size ? [...pool] : [17010000, 17020000, 17030000, 17040000, 17050000, 17060000];
  };
  const demoSkills = () => demoPool || [17010000, 17020000, 17030000, 17040000, 17050000, 17060000];
  let demoTimer = null;
  let demoCount = 0;
  // Until when Settings' Preview (the meter's damage-numbers-preview event,
  // also in OBS) asked for sample hits.
  let previewUntil = 0;
  const demoWanted = () => {
    if (body.classList.contains("layoutEditing")) return true;
    if (previewUntil > Date.now()) return true;
    try {
      return Number(localStorage.getItem(O.PREVIEW_KEY) || 0) > Date.now();
    } catch {
      return false;
    }
  };
  const demoStep = () => {
    demoTimer = null;
    if (!demoWanted()) {
      // Built again at the next preview: the class may have changed.
      demoPool = null;
      return;
    }
    demoCount += 1;
    const skills = demoSkills();
    const big = demoCount % 9 === 0;
    const crit = big || Math.random() < 0.3;
    const base = 4000 + Math.random() * 9000;
    // With healing shown, one sample in four is one of your class's heals.
    const heals = o.heals ? demoHeals() : [];
    if (heals.length && Math.random() < 0.25) {
      take([{ at: Date.now(), skill: heals[Math.floor(Math.random() * heals.length)], damage: Math.round(base * 0.8),
        hits: 1, crit: false, back: false, front: false, perfect: false, double: false, dot: Math.random() < 0.3, heal: true }], true);
      demoTimer = setTimeout(demoStep, 220 + Math.random() * 260);
      return;
    }
    // With the incoming side on, one sample in four lands on you: a
    // monster's hit, now and then a heal.
    if (twoSides() && Math.random() < 0.25) {
      const heal = o.incomingHeals && Math.random() < 0.3;
      take([{ at: Date.now(), skill: heal ? (demoHeals()[0] || 17090000) : 2100010, damage: Math.round(base * (heal ? 0.6 : 0.4)),
        hits: 1, crit: !heal && Math.random() < 0.2, back: false, front: false, perfect: false, double: false, dot: false,
        heal, incoming: true }], true);
      demoTimer = setTimeout(demoStep, 220 + Math.random() * 260);
      return;
    }
    // Now and then a miss, when shown.
    if (o.misses && Math.random() < 0.1) {
      take([{ at: Date.now(), skill: skills[Math.floor(Math.random() * skills.length)], damage: 0, hits: 1, miss: true }], true);
      demoTimer = setTimeout(demoStep, 220 + Math.random() * 260);
      return;
    }
    // About a third from behind, a third from the front, the rest neither.
    const side = Math.random();
    take([{
      at: Date.now(),
      skill: skills[Math.floor(Math.random() * skills.length)],
      damage: Math.round(big ? base * 6 : crit ? base * 1.8 : base),
      hits: Math.random() < 0.25 ? 2 + Math.floor(Math.random() * 6) : 1,
      crit,
      back: side < 0.35,
      front: side >= 0.35 && side < 0.7,
      perfect: Math.random() < 0.2,
      double: Math.random() < 0.12,
      dot: false,
    }], true);
    demoTimer = setTimeout(demoStep, 220 + Math.random() * 260);
  };
  const maybeDemo = () => {
    if (demoTimer || !demoWanted()) return;
    demoTimer = setTimeout(demoStep, 50);
    if (!demoPool) buildDemoPool();
  };
  window.addEventListener("storage", (event) => {
    if (event.key === O.PREVIEW_KEY) maybeDemo();
  });

  // ---- wiring ---------------------------------------------------------------

  const loadSettings = async () => {
    try {
      const all = (await invoke?.("get_settings")) || {};
      Object.assign(window.__dnSettings, all);
      o = O.normalize(all[O.KEY]);
    } catch {
      o = O.normalize(null);
    }
  };

  const start = async () => {
    await loadSettings();
    try {
      await i18n?.init?.();
    } catch {
      // English fallbacks
    }
    // Locked always, outside the layout editor: clicks go through to the
    // game (damage_numbers.rs), so there is no lock to toggle; shown as a
    // plugin widget's locked outline is.
    document.querySelector(".label").textContent = `\u{1F512} ${t("damageNumbers.title", "Floating Numbers")}`;
    apply();
    listen?.("damage-hits", (event) => take(event.payload));
    listen?.("setting-changed", (event) => {
      const { key, value } = event.payload || {};
      window.__dnSettings[key] = value;
      if (key === O.KEY) {
        o = O.normalize(value);
        apply();
      } else if (key === "dpsMeter.language") {
        i18n?.setLanguage?.(value, { persist: false });
      }
    });
    listen?.("damage-numbers-preview", (event) => {
      previewUntil = Date.now() + Math.min(60000, Number(event.payload?.ms) || 10000);
      maybeDemo();
    });
    window.addEventListener("resize", () => {
      reflowSticky();
      drawGuides();
    });
    listen?.("layout-editing", (event) => {
      body.classList.toggle("layoutEditing", !!event.payload);
      drawGuides();
      maybeDemo();
    });
    document.addEventListener("mousedown", (event) => {
      if (event.button === 0) invoke?.("damage_numbers_drag").catch(() => {});
    });
    maybeDemo();
  };

  // For tests and the render check: draw a batch as if it came from the meter.
  window.__damageNumbers = { take, apply: (next) => { o = O.normalize(next); apply(); } };
  start();
})();
