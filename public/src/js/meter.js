// The figure beside a player's name, in the meter and in Details: combat
// power in thousands the way players quote it ("889k"; below 500 the raw
// number, since "0k" says nothing), gear score in full, or both ("889k ·
// 2,410"). Empty when the party roster never named the player: only your own
// party's members are on it. Shared with details.js, which loads after this
// file.
// One formatter, made once: toLocaleString() made a new one on every call,
// for every row on every update (a profile's busiest formatting, 2026-12-08).
const statNumber = new Intl.NumberFormat();
const partyStatText = (row, stat) => {
  if (stat === "off") return "";
  const gearScore = Number(row?.gearScore) || 0;
  const gearScoreText = gearScore > 0 ? statNumber.format(gearScore) : "";
  if (stat === "gearScore") return gearScoreText;
  const combatPower = Number(row?.combatPower) || 0;
  const thousands = Math.round(combatPower / 1000);
  const combatPowerText =
    combatPower <= 0 ? "" : thousands > 0 ? `${statNumber.format(thousands)}k` : statNumber.format(combatPower);
  if (stat === "both") return [combatPowerText, gearScoreText].filter(Boolean).join(" · ");
  return combatPowerText;
};

// A parse (Rust crate::ranks): its colour as the site's log pages give it
// (logs_stats.py PARSE_TIERS), the lowest percentile of each tier first
// matched from the top; none, a dash. Under PARSE_FEW logs in the pool the
// number is dimmed. Shared with details.js.
const PARSE_TIERS = [[100, "#e5cc80"], [99, "#e36baa"], [95, "#ff8000"], [75, "#c070f5"], [50, "#4a94ff"], [25, "#1eff00"], [0, "#9097a5"]];
const PARSE_NONE = "#3a4060";
const PARSE_FEW = 30;
// The tooltip's CP and DPS figures, short: 102k, 23k, 4.7k, 1.2M (whole
// thousands from 10k up, one decimal below; a trailing .0 dropped).
const parseShort = (x) => {
  const n = Math.round(Number(x));
  const one = (v) => (Math.round(v * 10) / 10).toString();
  if (n >= 1e6) return `${one(n / 1e6)}M`;
  if (n >= 1e4) return `${Math.round(n / 1e3)}k`;
  if (n >= 1e3) return `${one(n / 1e3)}k`;
  return String(n);
};
// What a percentile means, in a word or two: 50 is the typical best, so
// "On track" starts well under it (a single ordinary fight lands around 25
// to 30 By CP, the pools being players' bests), and only past it does the
// word rise. Highest band first.
const PARSE_VERDICTS = [
  [90, "top", "Exceptional"],
  [65, "great", "Great"],
  [25, "onTrack", "On track"],
  [0, "low", "Room to grow"],
];
const parseVerdict = (pct) => {
  const [, key, fallback] = PARSE_VERDICTS.find(([min]) => pct >= min) || PARSE_VERDICTS[PARSE_VERDICTS.length - 1];
  return window.i18n?.t?.(`meter.parseVerdict.${key}`, fallback) ?? fallback;
};

const parseView = (parse) => {
  const t = (key, fallback, vars) => window.i18n?.format?.(key, vars || {}, fallback) ?? fallback;
  const pct = parse && Number.isFinite(Number(parse.pct)) && parse.pct !== null ? Math.round(Number(parse.pct)) : null;
  const n = Math.max(0, Number(parse?.n) || 0);
  if (pct === null) {
    return { text: "–", color: PARSE_NONE, few: false, title: t("meter.parseNone", "Not ranked: under 5% of the damage, or too few logs for this boss and class") };
  }
  const few = n < PARSE_FEW;
  const title = t("meter.parse", `Percentile ${pct}: ahead of ${pct}% of ${n} logs on this boss with this class`, { pct, n });
  const verdict = parseVerdict(pct);
  const lines = [title, `${verdict}: ${t("meter.parseScale", "50 is typical")}`];
  if (few) lines.push(t("meter.parseFew", `Few logs yet (${n})`, { n }));
  // "By CP" chosen, but the overall one shown (parsePick): marked.
  if (parse.overall) lines.push(t("meter.parseCpUnknown", "CP unknown: compared with all players"));
  // By CP: the DPS players of this CP reach (Rust ranks::Figures; the log
  // viewer's parses.json gives the same "fig"). Never on the overall one.
  const fig = !parse.overall && parse.fig && typeof parse.fig === "object" ? parse.fig : null;
  if (fig && [fig.cp, fig.typ, fig.p75, fig.p90].every((x) => Number.isFinite(Number(x)) && Number(x) > 0)) {
    const [cp, p50, p75, p90] = [fig.cp, fig.typ, fig.p75, fig.p90].map(parseShort);
    lines.push(t("meter.parseFigures", `Best DPS at ${cp} CP: typical ${p50}/s, top 25% ${p75}/s, top 10% ${p90}/s`, { cp, p50, p75, p90 }));
  }
  return {
    text: parse.overall ? `${pct}°` : String(pct),
    color: (PARSE_TIERS.find(([min]) => pct >= min) || PARSE_TIERS[PARSE_TIERS.length - 1])[1],
    few,
    pct,
    verdict,
    title: lines.join("\n"),
  };
};

// The parse to show for the metric menu's choice (core.js parseMode):
// "cp", the one by combat power, or where there is none (no CP known, no
// pool by CP) the overall one, marked "overall"; else the overall one.
// `fig`: the figures given beside the parse rather than in it (the log
// viewer's parses.json, "fig" per player), for the by-CP one only.
const parsePick = (parse, parseCp, mode, fig) => {
  if (mode !== "cp") return parse || null;
  if (parseCp) return fig && !parseCp.fig ? { ...parseCp, fig } : parseCp;
  return parse ? { ...parse, overall: true } : null;
};

// The choice as saved, for the Details and history panes: By CP unless
// Overall was picked.
const parseModeSaved = () => {
  try {
    return localStorage.getItem("dpsMeter.parseMode") === "overall" ? "overall" : "cp";
  } catch {
    return "cp";
  }
};

// The choice at start (core.js), through its storage helpers: By CP is the
// default. Once, on the first start of the version that made it so, the
// saved choice is set to By CP and a flag kept; after that a player's
// Overall stays, whatever later versions do.
const parseModeAtStart = (get, set) => {
  if (get("dpsMeter.parseModeMigrated") !== "1") {
    set("dpsMeter.parseMode", "cp");
    set("dpsMeter.parseModeMigrated", "1");
    return "cp";
  }
  return get("dpsMeter.parseMode") === "overall" ? "overall" : "cp";
};

// A parse's entrance, once per row per fight (core.js marks the fight, each
// row's turn and the highest parse): a pop like the floating numbers' crit
// (damageNumbers.js), rows a beat apart down the meter; the highest one
// last, after a pause, as a big crit lands, a shake, a flash ring in its
// tier's colour and a glow, with its row lit for a moment. Off in Settings
// (Animate parses as they appear), and with reduced motion.
const PARSE_STEP_MS = 180;
const PARSE_TOP_PAUSE_MS = 450;
// A parse this high shakes its row as it lands (orange and up).
const PARSE_SHAKE_FROM = 95;
// The row's shake as a number slams down: `strength` px, a little up and down.
const shakeRow = (rowEl, delay, strength, duration) => {
  const k = strength;
  rowEl.animate(
    [
      { transform: "translate(0, 0)" },
      { transform: `translate(${-k}px, ${k * 0.4}px)`, offset: 0.12 },
      { transform: `translate(${k * 0.9}px, ${-k * 0.3}px)`, offset: 0.28 },
      { transform: `translate(${-k * 0.6}px, ${k * 0.2}px)`, offset: 0.46 },
      { transform: `translate(${k * 0.35}px, 0)`, offset: 0.66 },
      { transform: `translate(${-k * 0.15}px, 0)`, offset: 0.84 },
      { transform: "translate(0, 0)" },
    ],
    { duration, delay, easing: "ease-out" },
  );
};
const parseEntrance = (badge, rowEl, row, color) => {
  if (typeof badge.animate !== "function") return;
  if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
  const easing = "cubic-bezier(0.2, 0.8, 0.3, 1)";
  const pct = Number(row.parse?.pct);
  const high = Number.isFinite(pct) && row.parse?.pct !== null && pct >= PARSE_SHAKE_FROM;
  if (!row.parseTop) {
    const delay = (Number(row.parseOrder) || 0) * PARSE_STEP_MS;
    // Flies in from above and lands on the bar, a small bounce.
    badge.animate(
      [
        { transform: "translateY(-26px) scale(1.6)", opacity: 0 },
        { transform: "translateY(-10px) scale(1.3)", opacity: 1, offset: 0.4 },
        { transform: "translateY(2px) scale(0.9)", offset: 0.7 },
        { transform: "translateY(-1px) scale(1.03)", offset: 0.85 },
        { transform: "translateY(0) scale(1)", opacity: 1 },
      ],
      { duration: 360, delay, easing: "cubic-bezier(0.5, 0, 0.6, 1)", fill: "backwards" },
    );
    // Landing: a high one shakes its row.
    if (high) shakeRow(rowEl, delay + 250, 2.5, 320);
    return;
  }
  const delay = Math.max(0, Number(row.parseCount) - 1) * PARSE_STEP_MS + PARSE_TOP_PAUSE_MS;
  // The highest drops from higher and bigger, and slams down.
  badge.animate(
    [
      { transform: "translateY(-44px) scale(2.6)", opacity: 0, offset: 0 },
      { transform: "translateY(-14px) scale(1.8)", opacity: 1, offset: 0.25 },
      { transform: "translateY(2px) scale(0.88)", opacity: 1, offset: 0.45 },
      { transform: "scale(1) translateX(-3px)", offset: 0.6 },
      { transform: "scale(1) translateX(3px)", offset: 0.75 },
      { transform: "scale(1) translateX(-2px)", offset: 0.88 },
      { transform: "scale(1)", opacity: 1, offset: 1 },
    ],
    { duration: 520, delay, easing, fill: "backwards" },
  );
  // The winner's slam (the big pop's low point): its row shakes hard, more
  // so for a high one.
  shakeRow(rowEl, delay + 230, high ? 5 : 3, high ? 560 : 420);
  const flash = document.createElement("span");
  flash.className = "parseFlash";
  flash.style.setProperty("--parse-color", color);
  badge.appendChild(flash);
  flash.animate([{ transform: "scale(0.3)", opacity: 0.95 }, { transform: "scale(2.4)", opacity: 0 }],
    { duration: 620, delay: delay + 225, easing: "ease-out", fill: "both" }).onfinish = () => flash.remove();
  badge.animate(
    [{ boxShadow: `0 0 0 0 ${color}` }, { boxShadow: `0 0 10px 2px ${color}`, offset: 0.3 }, { boxShadow: `0 0 0 0 transparent` }],
    { duration: 1600, delay: delay + 240, easing: "ease-out" },
  );
  rowEl.animate(
    [{ boxShadow: `inset 0 0 0 1px ${color}`, filter: "brightness(1.25)" }, { boxShadow: "inset 0 0 0 1px transparent", filter: "brightness(1)" }],
    { duration: 1400, delay: delay + 230, easing: "ease-out" },
  );
};

// A row's texture offset, 0-719px, the same every time for the same id.
const textureOffsetFor = (id) => {
  let hash = 2166136261;
  for (const ch of String(id)) hash = Math.imul(hash ^ ch.charCodeAt(0), 16777619);
  return (hash >>> 0) % 720;
};

// The smallest change of a bar's length (share of the row) that glides;
// smaller ones jump there (see renderRows).
const GLIDE_MIN_JUMP = 0.03;

const createMeterUI = ({
  elList,
  dpsFormatter,
  getUserName,
  onClickUserRow,
  onHoverUserRow,
  onLeaveUserRow,
  getMetric,
  getSortDirection,
  getPinUserToTop,
  getPlayerLimit,
  getPartyStat,
  getJobColor,
}) => {
  const MAX_CACHE = 32;
  const cjkRegex = /[\u3400-\u9FFF\uF900-\uFAFF]/;
  // Rows glide to their new places when the order changes (renderRows); not
  // where the system asks for less motion.
  const REORDER_GLIDE = !window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
  // The narrowest a readout column gets, in characters (renderRows).
  const READOUT_MIN_CHARS = 6;
  const classIconSrcByJob = new Map();

  const rowViewById = new Map();
  let lastVisibleIds = new Set();
  let pendingRenderRows = null;
  let renderRowsRafId = 0;

  const nowMs = () => (typeof performance !== "undefined" ? performance.now() : Date.now());

  // Forget what each row last drew, so the next refresh redraws it (the
  // party stat setting changed).
  const invalidateRows = () => {
    for (const view of rowViewById.values()) view.lastCombatPowerText = undefined;
  };

  const createRowView = (id) => {
    const rowEl = document.createElement("div");
    rowEl.className = "item";
    rowEl.style.display = "none";
    rowEl.dataset.rowId = String(id);
    // Where this row's bar texture starts with "Offset textures" on: a place
    // of its own, from its id, so it stays put as rows change places.
    rowEl.style.setProperty("--tex-x", `${-textureOffsetFor(id)}px`);

    // The bar spans the full row, so 100% reads as 100%. The readout keeps
    // its own scrim (see .dps in styles.css) for where the bar passes behind.
    const fillTrackEl = document.createElement("div");
    fillTrackEl.className = "fillTrack";

    const fillEl = document.createElement("div");
    fillEl.className = "fill";
    fillTrackEl.appendChild(fillEl);

    const contentEl = document.createElement("div");
    contentEl.className = "content";

    // Ladder position by damage. Kept separate from row order so that
    // "pin me to top" moves the row without misreporting the rank.
    const rankEl = document.createElement("span");
    rankEl.className = "rank";

    const classIconEl = document.createElement("div");
    classIconEl.className = "classIcon";

    const classIconImg = document.createElement("img");
    classIconImg.className = "classIconImg";
    classIconImg.style.visibility = "hidden";

    classIconImg.draggable = false;

    classIconEl.appendChild(classIconImg);

    const nameEl = document.createElement("div");
    nameEl.className = "name";

    // Supporter badge. Sits between the name and the combat power, hidden
    // unless the roster names this player. Inline SVG rather than a lucide
    // `data-lucide` element because rows are built and rebuilt constantly and
    // lucide only swaps placeholders when createIcons() runs.
    const supporterBadgeEl = document.createElement("span");
    supporterBadgeEl.className = "supporterBadge";
    supporterBadgeEl.style.display = "none";
    supporterBadgeEl.setAttribute("aria-hidden", "true");
    supporterBadgeEl.innerHTML =
      '<svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor" stroke="rgba(28,16,0,0.9)" ' +
      'stroke-width="1.3" stroke-linejoin="round" paint-order="stroke" aria-hidden="true">' +
      '<path d="M3 9l4.6 3.4L12 6l4.4 6.4L21 9l-1.9 8.6H4.9z"/><rect x="4.6" y="18.6" width="14.8" height="2.4" rx="0.6"/>' +
      '<circle cx="3" cy="8.4" r="1.7"/><circle cx="12" cy="5" r="1.9"/><circle cx="21" cy="8.4" r="1.7"/></svg>' +
      // The flash across the crown and the stars round it (styles.css, html.supporterFlair).
      '<span class="supporterGlint"></span><span class="supporterSparkles"><i>✦</i><i>✦</i><i>✦</i><i>✦</i><i>✦</i></span>';

    // A party member who runs A2Tools too (party_presence.rs): a small tag.
    const a2toolsBadgeEl = document.createElement("span");
    a2toolsBadgeEl.className = "a2toolsBadge";
    a2toolsBadgeEl.style.display = "none";
    a2toolsBadgeEl.textContent = "A2";
    a2toolsBadgeEl.title = window.i18n?.t?.("meter.a2toolsUser", "Uses A2Tools") ?? "Uses A2Tools";

    // Party combat power, shown beside the name. Hidden unless the party roster
    // packet supplied a value for this player.
    // Deaths in the fight, a small badge after the name and its figure (shown
    // once above 0): its own element, so a long name's ellipsis never hides it.
    const deathCountEl = document.createElement("span");
    deathCountEl.className = "deathCount";
    deathCountEl.style.display = "none";

    // The parse (Parse in the metric menu): a coloured percentile.
    const parseEl = document.createElement("span");
    parseEl.className = "parseBadge";
    parseEl.style.display = "none";

    const combatPowerEl = document.createElement("span");
    combatPowerEl.className = "combatPower";
    combatPowerEl.style.display = "none";

    const dpsContainer = document.createElement("div");
    const dpsNumber = document.createElement("p");
    dpsContainer.className = "dps";
    const dpsContribution = document.createElement("p");
    dpsContribution.className = "dpsContribution";
    // The extra metrics ticked in the metric menu, after the main figure.
    const dpsExtra = document.createElement("p");
    dpsExtra.className = "dpsExtra";
    dpsExtra.style.display = "none";

    dpsContainer.appendChild(dpsNumber);
    dpsContainer.appendChild(dpsExtra);
    dpsContainer.appendChild(dpsContribution);

    contentEl.appendChild(rankEl);
    contentEl.appendChild(classIconEl);
    contentEl.appendChild(nameEl);
    contentEl.appendChild(supporterBadgeEl);
    contentEl.appendChild(a2toolsBadgeEl);
    // Combat power / gear score beside the name, as part of it (not a column).
    contentEl.appendChild(combatPowerEl);
    contentEl.appendChild(deathCountEl);
    // The name and its marks on the left; then the parse as a column lined up
    // down the list, against the readout.
    const spacerEl = document.createElement("span");
    spacerEl.className = "rowSpacer";
    contentEl.appendChild(spacerEl);
    contentEl.appendChild(parseEl);
    contentEl.appendChild(dpsContainer);
    rowEl.appendChild(fillTrackEl);
    rowEl.appendChild(contentEl);

    const view = {
      id,
      rowEl,
      prevContribClass: "",
      nameEl,
      supporterBadgeEl,
      a2toolsBadgeEl,
      combatPowerEl,
      rankEl,
      dpsContainer,
      classIconEl,
      classIconImg,
      dpsNumber,
      dpsExtra,
      dpsContribution,
      fillEl,
      currentRow: null,
      lastSeenAt: 0,
      isVisible: false,
      lastNameText: "",
      lastCombatPowerText: "",
      deathCountEl,
      lastDeaths: 0,
      parseEl,
      lastParseKey: "",
      lastParseFight: null,
      lastIsCjk: false,
      lastIsSupporter: false,
      lastMetricText: "",
      lastExtraText: "",
      lastContributionText: "",
      lastRankText: "",
      lastFillRatio: -1,
      lastClassIconSrc: "",
      lastIsUser: false,
      lastIsIdentifying: false,
      hoverRipplePlayed: false,
      hoverRippleTimer: null,
    };

    rowEl.addEventListener("mouseenter", (event) => {
      if (!view.hoverRipplePlayed) {
        view.rowEl.classList.add("hoverRippleOnce");
        view.hoverRipplePlayed = true;
        if (view.hoverRippleTimer) {
          clearTimeout(view.hoverRippleTimer);
        }
        view.hoverRippleTimer = setTimeout(() => {
          view.rowEl.classList.remove("hoverRippleOnce");
          view.hoverRippleTimer = null;
        }, 950);
      }
      onHoverUserRow?.(view.currentRow, event);
    });


    rowEl.addEventListener("mousemove", (event) => {
      // The tooltip coalesces pointer events into one update per display frame.
      onHoverUserRow?.(view.currentRow, event);
    });
    rowEl.addEventListener("mouseleave", () => {
      view.hoverRipplePlayed = false;
      if (view.hoverRippleTimer) {
        clearTimeout(view.hoverRippleTimer);
        view.hoverRippleTimer = null;
      }
      view.rowEl.classList.remove("hoverRippleOnce");
      onLeaveUserRow?.(view.currentRow);
    });

    rowEl.addEventListener("click", () => {
      // if (view.currentRow?.isUser)
      onClickUserRow?.(view.currentRow);
    });

    return view;
  };

  const getRowView = (id) => {
    let view = rowViewById.get(id);
    if (!view) {
      view = createRowView(id);
      rowViewById.set(id, view);
      elList.appendChild(view.rowEl);
    }
    return view;
  };

  const getDisplayRows = (sortedAll) => {
    const limit = (typeof getPlayerLimit === "function" ? getPlayerLimit() : 10) || 10;
    const topN = sortedAll.slice(0, limit);
    const user = sortedAll.find((x) => x.isUser);

    if (!user) return topN;
    const pinUser = typeof getPinUserToTop === "function" && getPinUserToTop();
    if (pinUser) {
      return [user, ...topN.filter((row) => !row.isUser)];
    }
    if (topN.some((x) => x.isUser)) return topN;
    return [...topN, user];
  };

  const pruneCache = (keepIds) => {
    if (rowViewById.size <= MAX_CACHE) return;

    const candidates = [];
    for (const [id, view] of rowViewById) {
      if (keepIds.has(id)) {
        continue;
      }
      candidates.push({ id, t: view.lastSeenAt || 0 });
    }

    candidates.sort((a, b) => a.t - b.t); // 오래된거 제거

    for (let i = 0; rowViewById.size > MAX_CACHE && i < candidates.length; i++) {
      const id = candidates[i].id;
      const view = rowViewById.get(id);
      if (!view) continue;
      view.rowEl.remove();
      rowViewById.delete(id);
    }
  };

  const resolveMetric = (row) => {
    if (typeof getMetric === "function") {
      return getMetric(row);
    }
    const dps = Number(row?.dps) || 0;
    const suffix = window.i18n?.t?.("meter.dpsSuffix", "/s") ?? "/s";
    return { value: dps, text: `${dpsFormatter.format(dps)}${suffix}` };
  };

  let lastOrderKey = "";
  // Each metric's widest figure on the rows, in characters, so the same
  // metric lines up down the rows (styles.css --mw-<metric>).
  const columnWidths = new Map();

  const renderRows = (rows, rankById) => {
    const now = nowMs();
    const nextVisibleIds = new Set();

    const hadRows = elList.classList.contains("hasRows");
    const hasRows = rows.length > 0;
    if (hadRows !== hasRows) {
      elList.classList.toggle("hasRows", hasRows);
    }

    let topMetric = 1;
    for (const row of rows) {
      const metricValue = Number(resolveMetric(row)?.value) || 0;
      if (metricValue > topMetric) topMetric = metricValue;
    }
    const visibleTotalDamage = rows.reduce((sum, row) => sum + (Number(row?.totalDamage) || 0), 0);

    // Build order key to detect if DOM reordering is needed
    let orderKey = "";
    const validRows = [];
    for (const row of rows) {
      if (!row) continue;
      const id = row.id ?? row.name;
      if (!id) continue;
      validRows.push({ row, id });
      orderKey += id + ",";
    }

    const needsReorder = orderKey !== lastOrderKey;
    lastOrderKey = orderKey;
    // Where each row is on screen before a re-sort (any glide still under
    // way included), so after it each can glide from there to its new place.
    const before = needsReorder && REORDER_GLIDE ? new Map() : null;
    if (before) {
      for (const [id, view] of rowViewById) {
        if (view.isVisible) before.set(id, view.rowEl.getBoundingClientRect().top);
      }
    }
    const widest = new Map();
    const widen = (mode, text) => {
      if (mode) widest.set(mode, Math.max(widest.get(mode) || 0, String(text).length));
    };

    // A reorder moves only the rows out of place (after the one above them):
    // re-appending every row restarted each one's animations, supporter
    // names' gold among them, on every change of order.
    let prevRowEl = null;
    for (const [pos, { row, id }] of validRows.entries()) {
      nextVisibleIds.add(id);

      const view = getRowView(id);
      view.currentRow = row;
      view.lastSeenAt = now;

      // The row's place from the top, for themes that colour bars by it
      // (Spectrum, Aurora in styles.css).
      if (view.lastPos !== pos) {
        view.rowEl.style.setProperty("--row-pos", String(pos));
        view.lastPos = pos;
      }

      if (!view.isVisible) {
        view.rowEl.style.display = "";
        view.isVisible = true;
      }

      const isUser = !!row.isUser;
      if (view.lastIsUser !== isUser) {
        view.rowEl.classList.toggle("isUser", isUser);
        view.lastIsUser = isUser;
      }

      const isOthers = !!row.isOthers;
      if (view.lastIsOthers !== isOthers) {
        view.rowEl.classList.toggle("isOthers", isOthers);
        view.lastIsOthers = isOthers;
      }

      const isIdentifying = !!row.isIdentifying;
      if (view.lastIsIdentifying !== isIdentifying) {
        view.rowEl.classList.toggle("isIdentifying", isIdentifying);
        view.lastIsIdentifying = isIdentifying;
      }

      const rowId = row.id ?? row.name ?? "";
      const nameText = row.isIdentifying
        ? window.i18n?.format?.("meter.identifyingPlayer", { id: rowId }, `#${rowId}`) ??
          `#${rowId}`
        : row.name ?? "";
      if (view.lastNameText !== nameText) {
        view.nameEl.textContent = nameText;
        view.lastNameText = nameText;
      }

      const isCjk = cjkRegex.test(nameText);
      // Its own cached field rather than folded into the name: lastNameText
      // short-circuits when the text is unchanged, so a supporter whose name
      // stays the same would never get the class applied.
      const isSupporter = !!row.isSupporter;
      if (view.lastIsSupporter !== isSupporter) {
        view.nameEl.classList.toggle("isSupporter", isSupporter);
        view.rowEl.classList.toggle("isSupporterRow", isSupporter);
        view.supporterBadgeEl.style.display = isSupporter ? "inline-flex" : "none";
        view.lastIsSupporter = isSupporter;
      }

      const usesA2tools = !!row.usesA2tools && !row.isUser;
      if (view.lastUsesA2tools !== usesA2tools) {
        view.a2toolsBadgeEl.style.display = usesA2tools ? "inline-flex" : "none";
        view.lastUsesA2tools = usesA2tools;
      }

      if (view.lastIsCjk !== isCjk) {
        view.nameEl.classList.toggle("isCjk", isCjk);
        view.lastIsCjk = isCjk;
      }

      // Beside the name: combat power or gear score, as Settings → Meter
      // Settings says (partyStatText, above).
      const combatPowerText = partyStatText(row, getPartyStat?.());
      if (view.lastCombatPowerText !== combatPowerText) {
        view.combatPowerEl.textContent = combatPowerText;
        view.combatPowerEl.style.display = combatPowerText ? "" : "none";
        view.lastCombatPowerText = combatPowerText;
      }
      const deaths = Math.max(0, Number(row.deaths) || 0);
      if (view.lastDeaths !== deaths) {
        view.deathCountEl.textContent = deaths ? String(deaths) : "";
        view.deathCountEl.style.display = deaths ? "" : "none";
        view.deathCountEl.title = deaths
          ? window.i18n?.format?.("meter.deaths", { count: deaths }, `Died ${deaths} times in this fight`) ??
            `Died ${deaths} times in this fight`
          : "";
        view.lastDeaths = deaths;
      }
      // The parse: on a boss with pools (parseAny), a number or a dash; on
      // anything else nothing, so a trash pull isn't a column of dashes.
      // A party member with no damage yet: nothing to rank, no badge.
      const parseShown = !!row.parseAny && !row.isOthers && (!!row.parse || Number(row.dps) > 0);
      const pv = parseShown ? parseView(row.parse) : null;
      const parseKey = pv ? `${pv.text}|${pv.color}|${pv.few}|${pv.title}` : (row.parseAny ? "slot" : "");
      if (view.lastParseKey !== parseKey) {
        view.parseEl.textContent = pv ? pv.text : "";
        // On a ranked boss every row keeps the badge's slot, empty where it
        // has none, so the combat power beside it stays in its column.
        view.parseEl.style.display = pv || row.parseAny ? "" : "none";
        view.parseEl.style.visibility = pv ? "" : "hidden";
        if (pv) view.parseEl.style.setProperty("--parse-color", pv.color);
        else view.parseEl.style.removeProperty("--parse-color");
        view.parseEl.classList.toggle("few", !!pv?.few);
        view.parseEl.classList.toggle("gold", pv?.text === "100" || pv?.text === "100°");
        view.parseEl.classList.toggle("none", pv?.text === "–");
        // What it means shows at the top of the row's hover card (core.js
        // renderHoverTooltip), not as a tooltip of the badge's own.
        view.parseEl.title = "";
        if (pv) view.parseEl.setAttribute("aria-label", pv.title);
        else view.parseEl.removeAttribute("aria-label");
        view.lastParseKey = parseKey;
      }
      // Its entrance, the first time it shows in this fight.
      if (pv && view.lastParseFight !== row.parseFight) {
        view.lastParseFight = row.parseFight;
        if (row.parseAnim !== false) parseEntrance(view.parseEl, view.rowEl, row, pv.color);
      }

      // "Unknown" is a row whose class is not known yet: no icon, rather than
      // a broken image of a file that does not exist (issue #9).
      // The class's colour, for a theme that colours each bar by class
      // ("AION2 (class colours)"); the others leave it unused.
      const classColor = (row.job && getJobColor?.(row.job)) || "";
      if (view.lastClassColor !== classColor) {
        if (classColor) view.rowEl.style.setProperty("--class-fill", classColor);
        else view.rowEl.style.removeProperty("--class-fill");
        view.lastClassColor = classColor;
      }
      if (row.job && row.job !== "Unknown") {
        if (!classIconSrcByJob.has(row.job)) {
          classIconSrcByJob.set(row.job, `./assets/${row.job}.png`);
        }
        const src = classIconSrcByJob.get(row.job);
        if (view.lastClassIconSrc !== src) {
          view.classIconImg.src = src;
          view.lastClassIconSrc = src;
        }
        if (view.classIconImg.style.visibility !== "visible") {
          view.classIconImg.style.visibility = "visible";
        }
      } else {
        if (view.lastClassIconSrc) {
          view.lastClassIconSrc = "";
          view.classIconImg.removeAttribute("src");
        }
        if (view.classIconImg.style.visibility !== "hidden") {
          view.classIconImg.style.visibility = "hidden";
        }
      }

      const metric = resolveMetric(row) || { value: 0, text: "-" };
      const metricValue = Number(metric.value) || 0;
      const damageContribution =
        visibleTotalDamage > 0 ? (Number(row.totalDamage) / visibleTotalDamage) * 100 : 0;

      let contributionClass = "";
      if (damageContribution < 3) {
        contributionClass = "error";
      } else if (damageContribution < 5) {
        contributionClass = "warning";
      }
      if (view.prevContribClass !== contributionClass) {
        if (view.prevContribClass) {
          view.rowEl.classList.remove(view.prevContribClass);
        }
        if (contributionClass) {
          view.rowEl.classList.add(contributionClass);
        }
        view.prevContribClass = contributionClass;
      }

      const metricText = metric.text;
      if (view.lastMetricText !== metricText) {
        view.dpsNumber.textContent = metricText;
        view.lastMetricText = metricText;
      }
      // Each metric in its own colour (data-metric, styles.css).
      const metricMode = metric.mode || "";
      widen(metricMode, metricText);
      if (view.dpsNumber.dataset.metric !== metricMode) view.dpsNumber.dataset.metric = metricMode;
      const extras = Array.isArray(metric.extras) ? metric.extras : [];
      for (const e of extras) widen(e.mode, e.text);
      const extraText = extras.map((e) => `${e.mode}:${e.text}`).join("|");
      if (view.lastExtraText !== extraText) {
        view.dpsExtra.replaceChildren(
          ...extras.map((e) => {
            const span = document.createElement("span");
            span.dataset.metric = e.mode;
            span.textContent = e.text;
            return span;
          }),
        );
        view.dpsExtra.style.display = extraText ? "" : "none";
        view.lastExtraText = extraText;
      }

      const contributionText = `${damageContribution.toFixed(1)}%`;
      if (view.lastContributionText !== contributionText) {
        view.dpsContribution.textContent = contributionText;
        view.lastContributionText = contributionText;
      }

      const rankText = String(rankById?.get(id) ?? "");
      if (view.lastRankText !== rankText) {
        view.rankEl.textContent = rankText;
        view.rowEl.classList.toggle("isRankOne", rankText === "1");
        view.lastRankText = rankText;
      }

      const ratio = Math.max(0, Math.min(1, metricValue / topMetric));
      if (view.lastFillRatio !== ratio) {
        // Width rather than scaleX: the bar's lit leading edge is a fixed
        // 2px child, and a scaled parent would squash it (and its glow) by
        // the fill ratio. Six absolutely-positioned rows, rAF-throttled, so
        // the layout cost is not measurable.
        // It glides only when the change shows: each glide step re-lays and
        // repaints the bar (its texture too), and in a steady fight most
        // updates move it by a hair, so gliding them all kept every bar
        // animating, about half the meter's drawing (2026-10-29).
        const jump = Math.abs(ratio - (view.lastFillRatio ?? 0));
        view.fillEl.classList.toggle("noGlide", jump < GLIDE_MIN_JUMP);
        view.fillEl.style.width = `${(ratio * 100).toFixed(2)}%`;
        view.lastFillRatio = ratio;
      }

      // Only touch DOM order when the sorted list actually changed, and then
      // only rows out of place.
      if (needsReorder && prevRowEl && prevRowEl.nextSibling !== view.rowEl) {
        elList.insertBefore(view.rowEl, prevRowEl.nextSibling);
      }
      prevRowEl = view.rowEl;
    }

    for (const id of lastVisibleIds) {
      if (nextVisibleIds.has(id)) continue;
      const view = rowViewById.get(id);
      if (view && view.isVisible) {
        view.rowEl.style.display = "none";
        view.isVisible = false;
      }
    }

    lastVisibleIds = nextVisibleIds;

    // The re-sort's glide: each row that moved slides from where it was to
    // its new place. Only a transform, which the graphics card does, and
    // only on a change of order (a few times a fight).
    if (before?.size) {
      for (const id of nextVisibleIds) {
        const from = before.get(id);
        const view = rowViewById.get(id);
        if (from == null || !view) continue;
        view.reorderGlide?.cancel();
        const dy = from - view.rowEl.getBoundingClientRect().top;
        if (Math.abs(dy) < 1) continue;
        view.reorderGlide = view.rowEl.animate(
          [{ transform: `translateY(${dy.toFixed(1)}px)` }, { transform: "translateY(0)" }],
          { duration: 260, easing: "cubic-bezier(0.2, 0.8, 0.2, 1)" },
        );
      }
    }

    // Set only when a column's widest figure changed length. Never under six
    // characters ("123.4k", "12.34m"): as the figures grew the readout
    // widened, and moved the combat power and parse columns beside it.
    for (const [mode, measured] of widest) {
      const chars = Math.max(measured, READOUT_MIN_CHARS);
      if (columnWidths.get(mode) === chars) continue;
      columnWidths.set(mode, chars);
      elList.style.setProperty(`--mw-${mode}`, `${chars}ch`);
    }

    pruneCache(nextVisibleIds);
  };

  const flushPendingRows = () => {
    renderRowsRafId = 0;
    const rows = pendingRenderRows;
    pendingRenderRows = null;
    if (!rows) return;
    try {
      drawRows(rows);
    } catch (err) {
      window.reportUiError?.("Meter rows failed to draw", err?.stack?.split("\n").slice(0, 3).join(" | ") || err?.message || String(err));
    }
  };

  const drawRows = (rows) => {

    const arr = Array.isArray(rows) ? rows.slice() : [];
    const sortDirection = typeof getSortDirection === "function" ? getSortDirection() : "desc";
    arr.sort((a, b) => {
      const aMetric = Number(resolveMetric(a)?.value) || 0;
      const bMetric = Number(resolveMetric(b)?.value) || 0;
      return sortDirection === "asc" ? aMetric - bMetric : bMetric - aMetric;
    });

    // Rank is always "1 = most damage", independent of the ascending /
    // descending list toggle and of pinning the user to the top.
    const rankById = new Map();
    arr
      .slice()
      .sort((a, b) => (Number(resolveMetric(b)?.value) || 0) - (Number(resolveMetric(a)?.value) || 0))
      .forEach((row, index) => {
        const id = row?.id ?? row?.name;
        if (id) rankById.set(id, index + 1);
      });

    renderRows(getDisplayRows(arr), rankById);
  };

  const updateFromRows = (rows) => {
    pendingRenderRows = rows;
    if (renderRowsRafId) return;
    renderRowsRafId = requestAnimationFrame(flushPendingRows);
  };
  const onResetMeterUi = () => {
    if (renderRowsRafId) {
      cancelAnimationFrame(renderRowsRafId);
      renderRowsRafId = 0;
    }
    pendingRenderRows = null;
    lastOrderKey = "";
    elList.classList.remove("hasRows");
    lastVisibleIds = new Set();

    const battleTimeEl = elList.querySelector(".battleTime");
    if (battleTimeEl) {
      elList.replaceChildren(battleTimeEl);
    } else {
      elList.replaceChildren();
    }

    rowViewById.clear();
    classIconSrcByJob.clear();
  };

  const getRowById = (id) => {
    if (id === null || id === undefined) return null;
    const view = rowViewById.get(id) || rowViewById.get(String(id));
    return view?.currentRow || null;
  };

  return { updateFromRows, onResetMeterUi, getRowById, invalidateRows };
};
