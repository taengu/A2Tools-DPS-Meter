// Details' Buffs section: one row per buff or debuff on the selected player,
// then the debuffs on the target, each a bar per time it was on over the
// fight's time, with its uptime. Fed by FightRecord.buffs (History) or by
// get_fight_buffs (a live fight); see src-tauri/src/combat/fight_buffs.rs.

// How a segment ended (`end_code` in fight_buffs.rs), as i18n keys under
// details.buffs.end.
const BUFF_END_KEYS = [
  "stacks", "expired", "takenOff", "removed", "recast", "gone",
  "mapLoad", "notListed", "pushedOut", "unseen", "stillOn", "replaced",
];
const BUFF_END_FALLBACK = {
  stacks: "Stacks changed",
  expired: "Expired",
  takenOff: "Taken off by a skill",
  removed: "Removed",
  recast: "Applied again by another caster",
  gone: "Target died or left",
  mapLoad: "Map changed",
  notListed: "Ended unseen",
  pushedOut: "Pushed out by a newer stack",
  unseen: "Ran out (no end seen)",
  stillOn: "Still on at the end of the fight",
  replaced: "Replaced by a new level",
};

// "start,end,stacks,how;..." into segments; anything malformed is skipped.
const parseBuffSegments = (segs) => {
  if (typeof segs !== "string" || !segs) return [];
  const out = [];
  for (const part of segs.split(";")) {
    const f = part.split(",").map(Number);
    if (f.length !== 4 || f.some((n) => !Number.isFinite(n))) continue;
    const [start, end, stacks, how] = f;
    if (end < start) continue;
    out.push({ start, end, stacks, how });
  }
  return out;
};

// Pieces of constant stacks joined back into the times the buff was on: a
// piece that ended in a stack change (how 0) runs on into the next. Returns
// the applications and, per piece, the index of its application.
const joinBuffApplications = (segments) => {
  const apps = [];
  const appOf = [];
  let current = null;
  for (const s of segments) {
    if (current && current.how === 0 && current.end === s.start) {
      current.end = s.end;
      current.how = s.how;
      current.maxStacks = Math.max(current.maxStacks, s.stacks);
    } else {
      current = { start: s.start, end: s.end, how: s.how, maxStacks: s.stacks };
      apps.push(current);
    }
    appOf.push(apps.length - 1);
  }
  return { apps, appOf };
};

// Bars for a lane: left and width in percent of the fight, cut to it. Each
// keeps its piece and the application it belongs to, for the tooltip.
const layoutBuffSegments = (segments, durationMs) => {
  const duration = Number(durationMs) || 0;
  if (duration <= 0 || !Array.isArray(segments)) return [];
  const { apps, appOf } = joinBuffApplications(segments);
  const round = (v) => Math.round(v * 1000) / 1000;
  const out = [];
  segments.forEach((s, i) => {
    const from = Math.max(0, s.start);
    const to = Math.min(duration, s.end);
    if (to <= from) return;
    out.push({
      left: round((from / duration) * 100),
      width: round(((to - from) / duration) * 100),
      stacks: s.stacks,
      how: s.how,
      piece: s,
      app: apps[appOf[i]],
    });
  });
  return out;
};

// "87%"; "<1%" for a buff that was on, but briefly.
const formatBuffUptime = (upMs, durationMs) => {
  const duration = Number(durationMs) || 0;
  const up = Math.max(0, Number(upMs) || 0);
  if (duration <= 0) return "-";
  const pct = Math.min(100, (up / duration) * 100);
  if (up > 0 && pct < 1) return "<1%";
  return `${Math.round(pct)}%`;
};

// A stacking buff over the time it was on in the fight (cut to the fight):
// its stacks on average, weighted by time, and the most it held. Null when
// it never held more than one.
const buffStackSummary = (segments, durationMs) => {
  const duration = Number(durationMs) || 0;
  let on = 0;
  let weighted = 0;
  let most = 0;
  for (const s of Array.isArray(segments) ? segments : []) {
    const from = Math.max(0, s.start);
    const to = Math.min(duration, s.end);
    if (to <= from) continue;
    on += to - from;
    weighted += (to - from) * s.stacks;
    most = Math.max(most, s.stacks);
  }
  if (most < 2 || on <= 0) return null;
  return { avg: weighted / on, most };
};

// The stacks on at a moment of the fight; 0 while off. A stack change at
// that moment counts the new count.
const buffStacksAt = (segments, ms) => {
  let n = 0;
  for (const s of segments) if (s.start <= ms && ms < s.end) n = Math.max(n, s.stacks);
  return n;
};

// The stacks at a player's hits made while the buff was on (DoT ticks left
// out: they are not the player acting), apart from how many of their hits
// it was on for: an average with the off hits counted as 0 read as fewer
// stacks than the buff had. Per skill name too, the most-used first.
// `nameOf(skill)` names a skill row. Null when none of their hits had it on.
const buffStacksAtHits = (segments, skills, actorId, nameOf = (s) => String(s?.code ?? "")) => {
  const actor = Number(actorId);
  const per = new Map();
  let sum = 0;
  let on = 0;
  let hits = 0;
  for (const skill of Array.isArray(skills) ? skills : []) {
    if (!skill || skill.isDot || Number(skill.actorId) !== actor) continue;
    const times = Array.isArray(skill.hitTimestamps) ? skill.hitTimestamps : [];
    if (!times.length) continue;
    const name = nameOf(skill);
    const entry = per.get(name) || { name, sum: 0, on: 0, hits: 0 };
    for (const ts of times) {
      const n = buffStacksAt(segments, Number(ts));
      entry.hits += 1;
      hits += 1;
      if (n > 0) {
        entry.sum += n;
        entry.on += 1;
        sum += n;
        on += 1;
      }
    }
    per.set(name, entry);
  }
  if (!on) return null;
  const bySkill = [...per.values()]
    .filter((e) => e.on > 0)
    .map((e) => ({ name: e.name, on: e.on, hits: e.hits, avg: e.sum / e.on }))
    .sort((a, b) => b.on - a.on || a.name.localeCompare(b.name));
  return { avg: sum / on, on, hits, share: on / hits, skills: bySkill };
};

// "×1.6": stacks to a tenth.
const formatStacks = (value) => `×${(Math.round((Number(value) || 0) * 10) / 10).toFixed(1)}`;

// Fight time as m:ss, or m:ss.t with tenths; a time before the pull is
// negative.
const formatBuffTime = (ms, { tenths = false } = {}) => {
  const value = Number(ms) || 0;
  const sign = value < 0 ? "-" : "";
  const abs = Math.abs(value);
  const totalTenths = Math.floor(abs / 100);
  const minutes = Math.floor(totalTenths / 600);
  const seconds = Math.floor((totalTenths % 600) / 10);
  const base = `${sign}${minutes}:${String(seconds).padStart(2, "0")}`;
  return tenths ? `${base}.${totalTenths % 10}` : base;
};

// Ticks for the time axis: a round step giving at most `maxTicks` labels.
const buffAxisTicks = (durationMs, maxTicks = 8) => {
  const duration = Number(durationMs) || 0;
  if (duration <= 0) return [];
  const steps = [5, 10, 15, 30, 60, 120, 300, 600].map((s) => s * 1000);
  const step = steps.find((s) => duration / s <= maxTicks) || steps[steps.length - 1];
  const ticks = [];
  for (let t = 0; t <= duration; t += step) ticks.push({ ms: t, pct: (t / duration) * 100 });
  return ticks;
};

// ── The fight timeline's zoom ──
// details.js keeps one view of the fight, { from, to } in ms, for the chart,
// the buffs, the stagger, the casts, the axis, the cursor and the replay, so
// they all line up. These are its maths (no DOM; Node loads this file to test
// them). Fit is the whole fight; zoomed in, no less than FTL_MIN_SPAN_MS
// fills the lanes (all of a fight shorter than that).
const FTL_MIN_SPAN_MS = 10000;

// The view kept inside the fight and no narrower than the least span.
const ftlClampView = (view, durationMs, minSpanMs = FTL_MIN_SPAN_MS) => {
  const duration = Number(durationMs) || 0;
  if (duration <= 0) return { from: 0, to: 0 };
  const minSpan = Math.min(duration, Math.max(1, Number(minSpanMs) || 0));
  const from = Number(view?.from);
  const to = Number(view?.to);
  const start = Number.isFinite(from) ? from : 0;
  const end = Number.isFinite(to) ? to : duration;
  const span = Math.max(minSpan, Math.min(duration, end - start));
  const left = Math.max(0, Math.min(duration - span, start));
  return { from: left, to: left + span };
};

// The view shows the whole fight (within a hair: a live fight grows).
const ftlIsFit = (view, durationMs) => {
  const duration = Number(durationMs) || 0;
  if (duration <= 0 || !view) return true;
  return view.from <= 0 && view.to >= duration * 0.999;
};

// How many times closer than Fit the view is: 1 at Fit.
const ftlZoomLevel = (view, durationMs) => {
  const duration = Number(durationMs) || 0;
  const span = view ? view.to - view.from : duration;
  return duration > 0 && span > 0 ? duration / span : 1;
};

// The most a fight can be zoomed: its least span filling the lanes.
const ftlMaxZoom = (durationMs, minSpanMs = FTL_MIN_SPAN_MS) => {
  const duration = Number(durationMs) || 0;
  return duration > 0 ? Math.max(1, duration / Math.min(duration, minSpanMs)) : 1;
};

// Zoomed by `factor` (above 1 closer, below 1 further) about the moment
// `atMs`, which stays where it is in the lanes; about the middle without one.
const ftlZoomView = (view, factor, atMs, durationMs, minSpanMs = FTL_MIN_SPAN_MS) => {
  const v = ftlClampView(view, durationMs, minSpanMs);
  const span = v.to - v.from;
  const f = Number(factor);
  if (!(span > 0) || !(f > 0)) return v;
  const at = Number.isFinite(Number(atMs)) && atMs !== null
    ? Math.max(v.from, Math.min(v.to, Number(atMs)))
    : v.from + span / 2;
  const share = (at - v.from) / span;
  const next = span / f;
  return ftlClampView({ from: at - share * next, to: at - share * next + next }, durationMs, minSpanMs);
};

// Moved by `deltaMs` (later is positive), its span kept, stopping at the ends.
const ftlPanView = (view, deltaMs, durationMs, minSpanMs = FTL_MIN_SPAN_MS) => {
  const v = ftlClampView(view, durationMs, minSpanMs);
  const d = Number(deltaMs) || 0;
  return ftlClampView({ from: v.from + d, to: v.to + d }, durationMs, minSpanMs);
};

// The view that shows the moment `tMs`: the same one while it is in it;
// else moved so it sits a tenth in from the left (a replay playing on then
// has the rest of the view ahead of it).
const ftlFollowView = (view, tMs, durationMs, minSpanMs = FTL_MIN_SPAN_MS) => {
  const v = ftlClampView(view, durationMs, minSpanMs);
  const t = Number(tMs) || 0;
  if (t >= v.from && t <= v.to) return v;
  const span = v.to - v.from;
  return ftlClampView({ from: t - span * 0.1, to: t + span * 0.9 }, durationMs, minSpanMs);
};

// A round step giving at most `maxTicks` labels over `spanMs`: a second
// zoomed right in, ten minutes over the longest fights.
const FTL_TICK_STEPS_S = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1200];
const ftlTickStepMs = (spanMs, maxTicks = 10) => {
  const span = Number(spanMs) || 0;
  const most = Math.max(1, Number(maxTicks) || 1);
  const steps = FTL_TICK_STEPS_S.map((s) => s * 1000);
  return steps.find((s) => span / s <= most) || steps[steps.length - 1];
};

// The axis's ticks for the view: each step's multiple in it, at `pct` of the
// lanes; with the fight's end in view, the end too (labelled, and a tick
// crowding it left out). The chart and the casts draw their grid on these.
const ftlViewTicks = (view, durationMs, maxTicks = 10) => {
  const duration = Number(durationMs) || 0;
  const from = Number(view?.from) || 0;
  const to = Number(view?.to) || 0;
  const span = to - from;
  if (duration <= 0 || !(span > 0)) return [];
  const step = ftlTickStepMs(span, maxTicks);
  const times = [];
  for (let ms = Math.ceil(from / step - 1e-9) * step; ms <= to + 1e-6; ms += step) times.push(ms);
  const endShown = to >= duration - 0.5;
  if (endShown) {
    while (times.length && duration - times[times.length - 1] < step * 0.4) times.pop();
    times.push(duration);
  }
  const round = (v) => Math.round(v * 1000) / 1000;
  return times.map((ms) => ({
    ms,
    pct: round(((ms - from) / span) * 100),
    isEnd: endShown && ms === duration,
  }));
};

// A lane mark's left and width, in percent of the fight, as CSS that
// follows the zoom: the timeline sets --ftl-from (where the view starts, in
// percent of the fight) and --ftl-zoom; without them, plain percent. Bars
// are laid out again by the browser, not stretched, and panning sets two
// properties rather than drawing every lane again.
const ftlLeftCss = (pct) => `calc((${Number(pct) || 0} - var(--ftl-from, 0)) * var(--ftl-zoom, 1) * 1%)`;
const ftlWidthCss = (pct) => `calc(${Number(pct) || 0} * var(--ftl-zoom, 1) * 1%)`;

// Merge the pieces of several tracks into one: where any is on, the merged
// one is, with the most stacks of those on; a piece's end code is kept only
// where nothing continues past it (0, "runs on", elsewhere).
const unionBuffSegments = (lists) => {
  const pieces = lists.flat().filter((s) => s && s.end > s.start);
  if (!pieces.length) return [];
  const cuts = [...new Set(pieces.flatMap((s) => [s.start, s.end]))].sort((a, b) => a - b);
  const out = [];
  for (let i = 0; i + 1 < cuts.length; i += 1) {
    const a = cuts[i];
    const b = cuts[i + 1];
    const on = pieces.filter((s) => s.start <= a && s.end >= b);
    if (!on.length) continue;
    const stacks = Math.max(...on.map((s) => s.stacks));
    const goesOn = on.some((s) => s.end > b);
    const ending = on.filter((s) => s.end === b);
    const how = goesOn ? 0 : ending[ending.length - 1].how;
    const last = out[out.length - 1];
    if (last && last.end === a && last.how === 0 && last.stacks === stacks) {
      last.end = b;
      last.how = how;
    } else {
      out.push({ start: a, end: b, stacks, how });
    }
  }
  return out;
};

// One row per buff name and caster: the game applies some effects under more
// than one id (Sprint Mantra as 181600101 and 181600111, from two versions of
// the skill), which showed as the same buff twice with nearly the same bars.
// The merged row is on wherever either was; it keeps the id, and so the
// icon, of the one on longest. `nameOf(track)` is the shown name.
const mergeSameNameTracks = (tracks, nameOf, durationMs) => {
  const groups = new Map();
  for (const t of tracks) {
    const key = [nameOf(t), t.by, t.on, t.summon ? 1 : 0].join("|");
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(t);
  }
  const duration = Number(durationMs) || 0;
  const out = [];
  for (const list of groups.values()) {
    if (list.length === 1) {
      out.push(list[0]);
      continue;
    }
    const lead = list.reduce((a, b) => ((b.up || 0) > (a.up || 0) ? b : a));
    const segments = unionBuffSegments(list.map((t) => t._segments || parseBuffSegments(t.segs)));
    const up = segments.reduce((sum, s) => {
      const from = Math.max(0, s.start);
      const to = duration > 0 ? Math.min(duration, s.end) : s.end;
      return sum + Math.max(0, to - from);
    }, 0);
    out.push({ ...lead, _segments: segments, up, mergedIds: list.map((t) => t.id) });
  }
  return out;
};

const firstBuffStart = (track) => {
  const segs = track._segments || parseBuffSegments(track.segs);
  return segs.length ? segs[0].start : Infinity;
};

// The rows to show: the player's timed buffs, their passives, and what was
// on the target. `caster` is "all", "party" (cast by one of the fight's
// players) or "self" (cast by the selected player). `hidden`: abnormal ids
// the game never shows (abnormals.json), left out.
const selectBuffRows = (tracks, {
  targetId = null,
  playerId = null,
  actorIds = [],
  caster = "all",
  hidePassives = true,
  sort = "uptime",
  hidden = null,
} = {}) => {
  const party = new Set([...actorIds].map(Number));
  const target = Number(targetId);
  const player = playerId === null || playerId === undefined ? null : Number(playerId);
  const keep = (t) => {
    const by = Number(t.by);
    if (caster === "party") return party.has(by);
    if (caster === "self") return player !== null && by === player;
    return true;
  };
  const list = (Array.isArray(tracks) ? tracks : [])
    .filter((t) => !hidden?.has?.(String(t.id)))
    .map((t) => ({ ...t, _segments: parseBuffSegments(t.segs) }));
  const compare = sort === "first"
    ? (a, b) => firstBuffStart(a) - firstBuffStart(b) || (b.up || 0) - (a.up || 0) || a.id - b.id
    : (a, b) => (b.up || 0) - (a.up || 0) || firstBuffStart(a) - firstBuffStart(b) || a.id - b.id;
  const onPlayer = player === null ? [] : list.filter((t) => Number(t.on) === player && Number(t.on) !== target && keep(t));
  return {
    player: onPlayer.filter((t) => !t.passive).sort(compare),
    passives: hidePassives ? [] : onPlayer.filter((t) => t.passive).sort((a, b) => a.id - b.id),
    passiveCount: onPlayer.filter((t) => t.passive).length,
    target: list.filter((t) => Number(t.on) === target && !t.passive && keep(t)).sort(compare),
  };
};

// Class name (English or Korean, as actors carry them) to its i18n key.
const BUFF_CLASS_KEYS = {
  Gladiator: "GLADIATOR", 검성: "GLADIATOR",
  Templar: "TEMPLAR", 수호성: "TEMPLAR",
  Ranger: "RANGER", 궁성: "RANGER",
  Assassin: "ASSASSIN", 살성: "ASSASSIN",
  Sorcerer: "SORCERER", 마도성: "SORCERER",
  Cleric: "CLERIC", 치유성: "CLERIC",
  Spiritmaster: "ELEMENTALIST", Elementalist: "ELEMENTALIST", 정령성: "ELEMENTALIST",
  Chanter: "CHANTER", 호법성: "CHANTER",
  Brawler: "FIGHTER", Fighter: "FIGHTER", 권성: "FIGHTER",
};

const createBuffTimeline = ({ root, describeActor = () => null }) => {
  if (!root) return null;
  const i18n = window.i18n;
  const t = (key, fallback) => i18n?.t?.(key, fallback) ?? fallback;
  const fmt = (key, vars, fallback) => i18n?.format?.(key, vars, fallback) ?? fallback;

  const toolbar = root.querySelector(".buffToolbar");
  const body = root.querySelector(".buffBody");
  const tooltip = root.querySelector(".buffTooltip");
  // Fixed to the window, not clipped by the collapsible section.
  if (tooltip && document.body && tooltip.parentElement !== document.body) document.body.appendChild(tooltip);

  const options = { caster: "all", hidePassives: true, sort: "uptime" };
  try {
    const saved = JSON.parse(localStorage.getItem("dpsMeter.buffOptions") || "null");
    if (saved && typeof saved === "object") {
      if (["all", "party", "self"].includes(saved.caster)) options.caster = saved.caster;
      if (typeof saved.hidePassives === "boolean") options.hidePassives = saved.hidePassives;
      if (["uptime", "first"].includes(saved.sort)) options.sort = saved.sort;
    }
  } catch {
    // defaults
  }

  let data = null; // { tracks, durationMs, targetId, targetName, playerId, actorIds, older, loading }
  let abnormalNames = null; // { names, native }
  let abnormalIcons = null; // id -> icon file name
  let hiddenAbnormals = null; // ids the game never shows (Dodge's 3015)
  let namesLanguage = null;
  let namesPending = false;
  let iconsPending = false;

  const loadNames = () => {
    const lang = i18n?.getLanguage?.() || "en";
    if (namesPending || (abnormalNames && namesLanguage === lang)) return;
    if (!i18n?.loadAbnormalNames) return;
    namesPending = true;
    i18n.loadAbnormalNames().then((loaded) => {
      abnormalNames = loaded || { names: {}, native: true };
      namesLanguage = lang;
    }).catch(() => {
      abnormalNames = { names: {}, native: true };
      namesLanguage = lang;
    }).finally(() => {
      namesPending = false;
      render();
    });
  };

  const loadIcons = () => {
    if (abnormalIcons || iconsPending) return;
    iconsPending = true;
    const fromBridge = () => {
      try {
        return JSON.parse(window.javaBridge?.readResource?.("/data/abnormals.json") || "null");
      } catch {
        return null;
      }
    };
    fetch(new URL("./data/abnormals.json", document.baseURI).toString())
      .then((r) => (r.ok ? r.json() : fromBridge()))
      .catch(fromBridge)
      .then((table) => {
        const out = {};
        const list = table?.abnormals || {};
        for (const id of Object.keys(list)) {
          if (list[id]?.icon) out[id] = list[id].icon;
        }
        abnormalIcons = out;
        hiddenAbnormals = new Set((Array.isArray(table?.hidden) ? table.hidden : []).map(String));
      })
      .finally(() => {
        iconsPending = false;
        render();
      });
  };

  const buffName = (track) => {
    const id = String(track.id);
    const names = abnormalNames?.names || {};
    // No buff names in this language (Chinese): the skill that applied it,
    // in the language, before the English buff name.
    if (abnormalNames && !abnormalNames.native && track.skill) {
      const skillName = i18n?.getSkillName?.(track.skill, "");
      if (skillName) return skillName;
    }
    const name = names[id];
    if (typeof name === "string" && name.trim()) return name;
    const skillName = track.skill ? i18n?.getSkillName?.(track.skill, "") : "";
    if (skillName || familyName(track.skill)) return skillName || familyName(track.skill);
    // No buff name and no skill in the record: a nine-digit buff is mostly
    // its skill's code and a digit (122400071 is Judgment's 12240007; 525 of
    // the 759 named ones are their skill's name), so that skill's, or its
    // family's, name.
    const guess = /^\d{9}$/.test(id) ? Math.floor(Number(id) / 10) : 0;
    return (guess && (i18n?.getSkillName?.(guess, "") || familyName(guess))) || `#${id}`;
  };

  // A skill code the table lacks (a summon's aura, 17150001) is one of a
  // skill's codes: the table names its siblings (17150000 to 17150240 are
  // all "Divine Aura"). The nearest code below it, then above, in the same
  // first six digits; otherwise nothing.
  const familyName = (skill) => {
    const code = Number(skill);
    if (!(code > 0)) return "";
    const base = Math.floor(code / 100) * 100;
    for (let d = 1; d < 100; d += 1) {
      for (const c of [code - d, code + d]) {
        if (c < base || c >= base + 100) continue;
        const n = i18n?.getSkillName?.(c, "");
        if (n) return n;
      }
    }
    // Wider: the skill's first five digits (17150001 -> 1715000x..).
    const wide = Math.floor(code / 1000) * 1000;
    for (let c = wide; c < wide + 1000; c += 10) {
      const n = i18n?.getSkillName?.(c, "");
      if (n) return n;
    }
    return "";
  };

  const casterInfo = (id) => {
    const numeric = Number(id);
    if (!numeric) return { name: t("details.buffs.unknownCaster", "Unknown"), job: "", color: "" };
    if (data && numeric === Number(data.targetId)) {
      return { name: data.targetName || `#${numeric}`, job: "", color: "", isTarget: true };
    }
    const actor = describeActor(numeric);
    if (actor) return actor;
    return { name: `#${numeric}`, job: "", color: "" };
  };

  const classLabel = (job) => {
    const key = BUFF_CLASS_KEYS[job];
    return key ? t(`classes.${key}`, job) : job || "";
  };

  const persist = () => {
    try {
      localStorage.setItem("dpsMeter.buffOptions", JSON.stringify(options));
    } catch {
      // not kept
    }
  };

  const syncToolbar = () => {
    toolbar?.querySelectorAll?.("[data-buff-caster]")?.forEach((btn) => {
      btn.classList.toggle("isActive", btn.dataset.buffCaster === options.caster);
    });
    toolbar?.querySelectorAll?.("[data-buff-sort]")?.forEach((btn) => {
      btn.classList.toggle("isActive", btn.dataset.buffSort === options.sort);
    });
    const passives = toolbar?.querySelector?.(".buffPassivesBtn");
    if (passives) {
      passives.classList.toggle("isActive", !options.hidePassives);
      passives.setAttribute("aria-pressed", String(!options.hidePassives));
    }
  };

  toolbar?.addEventListener("click", (event) => {
    const btn = event.target.closest?.("button");
    if (!btn) return;
    if (btn.dataset.buffCaster) options.caster = btn.dataset.buffCaster;
    else if (btn.dataset.buffSort) options.sort = btn.dataset.buffSort;
    else if (btn.classList.contains("buffPassivesBtn")) options.hidePassives = !options.hidePassives;
    else return;
    persist();
    syncToolbar();
    render();
  });

  const note = (text) => {
    const el = document.createElement("div");
    el.className = "buffNote";
    el.textContent = text;
    return el;
  };

  // Icons are kept across renders (a live fight renders every 2 s), so an
  // image is not loaded again; a second row with the same icon gets a copy.
  const iconEls = new Map();
  let iconsUsed = new Set();
  const iconFor = (track) => {
    // Keyed by what it is drawn from: once the icon table loads, the key
    // changes and the buff's own icon replaces its skill's.
    const icon = abnormalIcons?.[String(track.id)] || "";
    const key = `${icon}:${track.skill || 0}:${abnormalIcons ? 1 : 0}`;
    let el = iconEls.get(key);
    if (!el) {
      if (iconEls.size > 600) iconEls.clear();
      el = createIcon(icon, track.skill);
      iconEls.set(key, el);
    }
    // A second row gets an icon of its own: a copy taken while the first
    // was still loading kept its placeholder. The image is cached by then.
    if (iconsUsed.has(key)) return createIcon(icon, track.skill);
    iconsUsed.add(key);
    return el;
  };

  const createIcon = (icon, skill) => {
    const img = document.createElement("img");
    img.className = "buffIcon";
    img.alt = "";
    img.loading = "lazy";
    img.referrerPolicy = "no-referrer";
    const candidates = window.skillIcons?.getAbnormalIconCandidates?.(icon, skill) || [];
    if (candidates.length && window.skillIcons?.applyIconToImage) {
      img.addEventListener("error", () => window.skillIcons?.handleImgError?.(img));
      window.skillIcons.applyIconToImage(img, { candidates });
      return img;
    }
    const dot = document.createElement("span");
    dot.className = "buffIcon buffIconDot";
    return dot;
  };

  // The bar's color says who cast it: the player themselves, a party
  // member (their class color), or anyone else (the boss, a stranger).
  // Your own buffs too are in your class colour: a generic "self" blue made
  // nearly every row of a player's own buffs the same blue.
  const barColor = (track) => {
    const by = Number(track.by);
    const caster = casterInfo(by);
    if (caster.isTarget) return "var(--buff-hostile)";
    if (caster.color) return caster.color;
    return data && by && by === Number(data.playerId) ? "var(--buff-self)" : "var(--buff-other)";
  };

  const row = (track, rowIndex) => {
    const el = document.createElement("div");
    el.className = "buffRow";
    el.dataset.row = String(rowIndex);

    // The name is in its bar's colour: who cast it (you, a party member in
    // their class colour, or the boss). Their name is in the tooltip; beside
    // the buff's own name it read as part of it.
    const color = barColor(track);
    const label = document.createElement("div");
    label.className = "buffLabel";
    label.appendChild(iconFor(track));
    const name = document.createElement("span");
    name.className = "buffName";
    name.textContent = buffName(track);
    name.style.color = color;
    label.appendChild(name);
    if (track.summon) {
      const tag = document.createElement("span");
      tag.className = "buffTag";
      tag.textContent = t("details.buffs.summonTag", "Summon");
      label.appendChild(tag);
    }
    el.appendChild(label);

    const lane = document.createElement("div");
    lane.className = "buffLane";
    const bars = layoutBuffSegments(track._segments, data.durationMs);
    const maxStacks = Math.max(1, ...bars.map((b) => b.stacks));
    bars.forEach((bar, barIndex) => {
      const b = document.createElement("div");
      b.className = "buffBar";
      b.style.left = ftlLeftCss(bar.left);
      b.style.width = ftlWidthCss(bar.width);
      b.style.background = color;
      // More stacks, more solid.
      b.style.opacity = String(maxStacks > 1 ? 0.45 + 0.55 * (bar.stacks / maxStacks) : 0.85);
      b.dataset.bar = String(barIndex);
      // The count only where it fits; narrower bars say it by their shade.
      if (bar.stacks > 1 && bar.width >= 2.5) {
        const n = document.createElement("span");
        n.className = "buffStacks";
        n.textContent = String(bar.stacks);
        b.appendChild(n);
      }
      lane.appendChild(b);
    });
    el.appendChild(lane);
    el._bars = bars;
    el._track = track;

    const up = document.createElement("div");
    up.className = "buffUptime";
    up.textContent = formatBuffUptime(track.up, data.durationMs);
    // A stacking buff: its stacks on average while on, under its uptime.
    const summary = buffStackSummary(track._segments, data.durationMs);
    if (summary) {
      const avg = document.createElement("span");
      avg.className = "buffAvgStacks";
      avg.textContent = formatStacks(summary.avg);
      up.appendChild(avg);
    }
    el.appendChild(up);
    el._stackSummary = summary;
    return el;
  };

  const group = (title, tracks, startIndex, rows) => {
    const g = document.createElement("div");
    g.className = "buffGroup";
    const header = document.createElement("div");
    header.className = "buffGroupHeader";
    const titleEl = document.createElement("span");
    titleEl.textContent = title;
    header.appendChild(titleEl);
    const count = document.createElement("span");
    count.className = "buffGroupCount";
    count.textContent = String(tracks.length);
    header.appendChild(count);
    g.appendChild(header);
    tracks.forEach((track, i) => {
      const r = row(track, startIndex + i);
      rows.push(r);
      g.appendChild(r);
    });
    return g;
  };

  const axis = () => {
    const el = document.createElement("div");
    el.className = "buffRow buffAxis";
    el.appendChild(document.createElement("div"));
    const lane = document.createElement("div");
    lane.className = "buffAxisLane";
    for (const tick of buffAxisTicks(data.durationMs)) {
      const span = document.createElement("span");
      span.style.left = `${tick.pct}%`;
      span.textContent = formatBuffTime(tick.ms);
      lane.appendChild(span);
    }
    el.appendChild(lane);
    const up = document.createElement("div");
    up.className = "buffUptime";
    up.textContent = t("details.buffs.uptime", "Up");
    el.appendChild(up);
    return el;
  };

  let rowEls = [];
  const render = () => {
    if (!body) return;
    hideTooltip();
    body.replaceChildren();
    rowEls = [];
    iconsUsed = new Set();
    syncToolbar();
    if (!data) return;
    if (data.older) {
      body.appendChild(note(t("details.buffs.older", "No buff data for this fight (recorded by an older version).")));
      return;
    }
    if (data.loading && !data.tracks) {
      body.appendChild(note(t("details.buffs.loading", "Loading...")));
      return;
    }
    loadNames();
    loadIcons();
    const tracks = Array.isArray(data.tracks) ? data.tracks : [];
    if (!tracks.length || !(Number(data.durationMs) > 0)) {
      body.appendChild(note(t("details.buffs.none", "No buffs or debuffs were seen in this fight.")));
      return;
    }
    const rows = selectBuffRows(tracks, { ...data, ...options, hidden: hiddenAbnormals });
    const sortRows = (list) => {
      const merged = mergeSameNameTracks(list, buffName, data.durationMs);
      if (merged.length === list.length) return list;
      return options.sort === "first"
        ? merged.sort((a, b) => firstBuffStart(a) - firstBuffStart(b) || (b.up || 0) - (a.up || 0) || a.id - b.id)
        : merged.sort((a, b) => (b.up || 0) - (a.up || 0) || firstBuffStart(a) - firstBuffStart(b) || a.id - b.id);
    };
    rows.player = sortRows(rows.player);
    rows.target = sortRows(rows.target);
    body.appendChild(axis());
    if (data.playerId === null || data.playerId === undefined) {
      body.appendChild(note(t("details.buffs.selectPlayer", "Select a player above to see their buffs.")));
    } else {
      const playerName = casterInfo(data.playerId).name;
      const g = group(playerName, rows.player, 0, rowEls);
      if (!rows.player.length) g.appendChild(note(t("details.buffs.noneShown", "None with these filters.")));
      if (rows.passives.length) {
        const p = document.createElement("div");
        p.className = "buffPassives";
        const label = document.createElement("span");
        label.className = "buffPassivesLabel";
        label.textContent = t("details.buffs.passives", "Passives");
        p.appendChild(label);
        const names = document.createElement("span");
        names.textContent = rows.passives.map(buffName).join(", ");
        p.appendChild(names);
        g.appendChild(p);
      }
      body.appendChild(g);
    }
    const tg = group(t("details.buffs.onTarget", "Debuffs on target"), rows.target, rowEls.length, rowEls);
    if (!rows.target.length) tg.appendChild(note(t("details.buffs.noneShown", "None with these filters.")));
    body.appendChild(tg);
  };

  // ── Tooltip ──
  const hideTooltip = () => {
    if (tooltip) tooltip.hidden = true;
  };
  const line = (text, cls) => {
    const div = document.createElement("div");
    if (cls) div.className = cls;
    div.textContent = text;
    return div;
  };
  const showTooltip = (rowEl, barIndex, event) => {
    if (!tooltip) return;
    const bar = rowEl?._bars?.[barIndex];
    const track = rowEl?._track;
    if (!bar || !track) return hideTooltip();
    const app = bar.app || bar.piece;
    const caster = casterInfo(track.by);
    const job = classLabel(caster.job);
    const endKey = BUFF_END_KEYS[app.how] || "removed";
    const lines = [
      line(buffName(track), "buffTooltipTitle"),
      line(fmt("details.buffs.castBy", { name: job ? `${caster.name} (${job})` : caster.name }, `Cast by ${caster.name}`)),
      line(`${formatBuffTime(app.start, { tenths: true })} – ${formatBuffTime(app.end, { tenths: true })} (${((app.end - app.start) / 1000).toFixed(1)} s)`),
    ];
    if (app.start < 0) lines.push(line(t("details.buffs.beforePull", "On before the fight began"), "buffTooltipSub"));
    if (bar.stacks > 1 || (app.maxStacks || 0) > 1) {
      lines.push(line(fmt("details.buffs.stacks", { n: bar.stacks }, `Stacks: ${bar.stacks}`)));
    }
    // Over the whole fight: stacks on average while on, and at the hits of
    // whoever it was on (a debuff on the target: its caster's), per skill.
    const summary = rowEl._stackSummary;
    if (summary) {
      const avg = formatStacks(summary.avg);
      lines.push(line(fmt(
        "details.buffs.avgStacks",
        { avg, most: summary.most },
        `Average ${avg} while on, most ${summary.most}`,
      ), "buffTooltipSub"));
      const target = Number(data?.targetId);
      const hitter = Number(track.on) === target ? Number(track.by) : Number(track.on);
      const nameOf = (s) => i18n?.getSkillName?.(s.code, "") || s.name || `#${s.code}`;
      const atHits = buffStacksAtHits(track._segments, data?.skills, hitter, nameOf);
      if (atHits) {
        const atAvg = formatStacks(atHits.avg);
        const pct = `${Math.round(atHits.share * 100)}%`;
        lines.push(line(fmt(
          "details.buffs.stacksAtHits",
          { avg: atAvg, pct },
          `At their hits while on: ${atAvg}, on for ${pct} of hits`,
        ), "buffTooltipSub"));
        for (const s of atHits.skills.slice(0, 4)) {
          lines.push(line(`${s.name} ${formatStacks(s.avg)} (${s.on}/${s.hits})`, "buffTooltipSkill"));
        }
      }
    }
    lines.push(line(fmt(
      "details.buffs.ended",
      { reason: t(`details.buffs.end.${endKey}`, BUFF_END_FALLBACK[endKey]) },
      BUFF_END_FALLBACK[endKey],
    ), "buffTooltipSub"));
    tooltip.replaceChildren(...lines);
    tooltip.hidden = false;
    moveTooltip(event);
  };
  const moveTooltip = (event) => {
    if (!tooltip || tooltip.hidden) return;
    const pad = 12;
    const w = tooltip.offsetWidth;
    const h = tooltip.offsetHeight;
    let x = event.clientX + pad;
    let y = event.clientY + pad;
    if (x + w > window.innerWidth - 4) x = Math.max(4, event.clientX - w - pad);
    if (y + h > window.innerHeight - 4) y = Math.max(4, event.clientY - h - pad);
    tooltip.style.left = `${x}px`;
    tooltip.style.top = `${y}px`;
  };
  body?.addEventListener("mouseover", (event) => {
    const barEl = event.target.closest?.(".buffBar");
    if (!barEl) return hideTooltip();
    showTooltip(barEl.closest(".buffRow"), Number(barEl.dataset.bar), event);
  });
  body?.addEventListener("mousemove", moveTooltip);
  body?.addEventListener("mouseleave", hideTooltip);

  i18n?.onChange?.(() => {
    abnormalNames = null;
    render();
  });
  syncToolbar();

  return {
    // `next`: { tracks, durationMs, targetId, targetName, playerId, actorIds,
    // skills (the details' rows, with hitTimestamps), older, loading }
    setData(next) {
      data = next;
      render();
    },
    render,
    clear() {
      data = null;
      render();
    },
  };
};

window.createBuffTimeline = createBuffTimeline;
window.ftlZoom = {
  FTL_MIN_SPAN_MS,
  clampView: ftlClampView,
  isFit: ftlIsFit,
  zoomLevel: ftlZoomLevel,
  maxZoom: ftlMaxZoom,
  zoomView: ftlZoomView,
  panView: ftlPanView,
  followView: ftlFollowView,
  tickStepMs: ftlTickStepMs,
  viewTicks: ftlViewTicks,
  leftCss: ftlLeftCss,
  widthCss: ftlWidthCss,
};
