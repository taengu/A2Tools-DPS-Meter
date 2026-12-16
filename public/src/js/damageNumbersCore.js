// Damage Numbers' decisions, apart from drawing (damageNumbers.js) so they
// can be tested: which hits show, merged how, how big, and when each starts.
(function initDamageNumbersCore(global) {
  const opts = () => global.damageNumbersOptions;

  // A batch of hits (damage_numbers.rs, ~33 ms of them) as the entries to
  // show: hidden skills and, unless shown, damage over time left out; with
  // "One number per cast", a skill's hits in the batch summed into one (its
  // hit labels and hit counts together), DoT ticks apart from direct hits.
  const entriesOf = (hits, o) => {
    const hidden = new Set(o.hidden || []);
    const out = [];
    const byKey = new Map();
    for (const h of hits || []) {
      if (!h || (!h.miss && !(Number(h.damage) > 0))) continue;
      if (!shown(h, o)) continue;
      const fam = opts().family(h.skill);
      if (hidden.has(fam)) continue;
      const entry = {
        skill: Number(h.skill) || 0,
        family: fam,
        damage: Number(h.damage),
        hits: Math.max(1, Number(h.hits) || 1),
        crit: !!h.crit,
        // How many of its records crit, for the hit count's "2 crit".
        crits: h.crit ? 1 : 0,
        back: !!h.back,
        front: !!h.front,
        perfect: !!h.perfect,
        double: !!h.double,
        dot: !!h.dot,
        heal: !!h.heal,
        // A potion or food goes on the side for you, when it shows.
        incoming: !!h.incoming || (!!h.item && twoSided(o)),
        item: !!h.item,
        miss: !!h.miss,
        at: Number(h.at) || 0,
      };
      if (!o.merge) {
        out.push(entry);
        continue;
      }
      const key = keyOf(entry);
      const into = byKey.get(key);
      if (!into) {
        byKey.set(key, entry);
        out.push(entry);
        continue;
      }
      addInto(into, entry);
    }
    return out;
  };

  // Both sides drawn: yours, and the one for hits and heals on you.
  const twoSided = (o) => !!o.incoming && o.style !== "single";

  // Whether a hit or heal is one the options show: each kind has its own
  // switch, yours and on you, direct and over time, and potions.
  const shown = (h, o) => {
    if (h.miss) return !!o.misses;
    if (h.item) return !!o.potions;
    if (h.incoming) {
      if (!twoSided(o)) return false;
      if (h.heal) return h.dot ? !!o.incomingHots : !!o.incomingHeals;
      return h.dot ? !!o.incomingDots : !!o.incomingHits;
    }
    if (h.heal) return !!o.heals && (!h.dot || !!o.hots);
    return !h.dot || !!o.dot;
  };

  // What entries add up by: the skill, heal or hit, tick or direct, and
  // whether it landed on you.
  const keyOf = (entry) =>
    `${entry.family}:${entry.heal ? "heal" : "hit"}:${entry.dot ? "tick" : "direct"}${entry.incoming ? ":in" : ""}${entry.miss ? ":miss" : ""}`;

  // One entry's hits added to another's.
  const addInto = (into, entry) => {
    into.damage += entry.damage;
    into.hits += entry.hits;
    into.crits = (into.crits || 0) + (entry.crits || 0);
    into.crit ||= entry.crit;
    into.back ||= entry.back;
    into.front ||= entry.front;
    into.perfect ||= entry.perfect;
    into.double ||= entry.double;
  };

  // Whether an entry is big enough to show (minDamage, minHeal).
  const passes = (entry, o) => entry.miss || entry.damage >= (Number(entry.heal ? o.minHeal : o.minDamage) || 0);

  // Entries gathered before they show: a skill's hits for `mergeWindow` ms
  // (with merging on), its ticks over time for `dotEvery` seconds; each
  // shown once its time is up, its hits added up. Others pass at once.
  class Hold {
    constructor() {
      this.held = new Map();
    }

    msFor(entry, o) {
      if (entry.dot) return Number(o.dotEvery) * 1000 || 0;
      return o.merge ? Number(o.mergeWindow) || 0 : 0;
    }

    // The entry back when it shows now, else null (held, or added to one held).
    offer(entry, now, o) {
      const ms = this.msFor(entry, o);
      if (!ms) return entry;
      const key = keyOf(entry);
      const into = this.held.get(key);
      if (into) addInto(into.entry, entry);
      else this.held.set(key, { entry: { ...entry }, until: now + ms });
      return null;
    }

    // Those whose time is up, in the order they were first held.
    due(now) {
      const out = [];
      for (const [key, item] of this.held) {
        if (now >= item.until) {
          out.push(item.entry);
          this.held.delete(key);
        }
      }
      return out;
    }

    // When the next one is due, or null.
    nextAt() {
      let at = null;
      for (const item of this.held.values()) if (at === null || item.until < at) at = item.until;
      return at;
    }

    clear() {
      this.held.clear();
    }
  }

  const median = (values) => {
    if (!values.length) return 0;
    const s = [...values].sort((a, b) => a - b);
    const m = s.length >> 1;
    return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
  };

  // Your last direct hits' damage, to judge each new one against: a crit in
  // the top bigCritTop% of them is a big crit (2x the median while there are
  // too few to rank); size follows damage against the median.
  class Tiers {
    constructor(keep = 60) {
      this.keep = keep;
      this.values = [];
    }

    note(entry) {
      if (entry.dot || entry.heal || entry.miss) return;
      this.values.push(entry.damage);
      if (this.values.length > this.keep) this.values.shift();
    }

    median() {
      return median(this.values);
    }

    // "normal", "crit" or "big", judged before the entry is noted.
    tierOf(entry, o) {
      if (entry.heal) return "heal";
      if (!entry.crit || entry.dot) return "normal";
      const v = this.values;
      if (v.length >= 12) {
        const sorted = [...v].sort((a, b) => b - a);
        const at = Math.max(0, Math.ceil((sorted.length * o.bigCritTop) / 100) - 1);
        return entry.damage >= sorted[at] ? "big" : "crit";
      }
      const m = median(v);
      return m > 0 && entry.damage >= 2 * m ? "big" : "crit";
    }

    // The font size in px for an entry of `tier`.
    sizeOf(entry, tier, o) {
      if (entry.miss) return o.size * 0.75;
      if (tier === "big") return (o.size * o.bigCritSize) / 100;
      if (tier === "heal") return o.size * (entry.dot ? 0.75 : 1);
      const m = this.median();
      const scale = m > 0 ? Math.min(1.3, Math.max(0.8, (entry.damage / m) ** 0.25)) : 1;
      let size = o.size * scale;
      if (tier === "crit") size *= o.critSize / 100;
      if (entry.dot) size *= 0.75;
      return size;
    }
  }

  const RANK = { heal: 0, normal: 0, crit: 1, big: 2 };
  // A waiting entry outranks another by tier, then by damage.
  const outranks = (a, b) => (RANK[a.tier] - RANK[b.tier]) || (a.entry.damage - b.entry.damage);

  // When each entry starts: at most one every duration/count seconds, so at
  // most `count` are on screen at once. Those that must wait queue up to
  // `waiting`: one of a skill already waiting is added to it; else the
  // weakest waiting one makes way, if the new one outranks it.
  class Release {
    constructor(waiting = 3) {
      this.waiting = waiting;
      this.queue = [];
      this.lastAt = -Infinity;
    }

    gap(o) {
      return (o.duration * 1000) / o.count;
    }

    // Offer an item ({ entry, tier }); returns it when it may start now.
    offer(item, now, o) {
      if (!this.queue.length && now - this.lastAt >= this.gap(o)) {
        this.lastAt = now;
        return item;
      }
      const same = this.queue.find((q) => keyOf(q.entry) === keyOf(item.entry));
      if (same) {
        addInto(same.entry, item.entry);
        if (RANK[item.tier] > RANK[same.tier]) same.tier = item.tier;
        return null;
      }
      if (this.queue.length < this.waiting) {
        this.queue.push(item);
        return null;
      }
      let weakest = 0;
      for (let i = 1; i < this.queue.length; i++) if (outranks(this.queue[weakest], this.queue[i]) > 0) weakest = i;
      if (outranks(item, this.queue[weakest]) > 0) this.queue[weakest] = item;
      return null;
    }

    // The waiting entry that may start now, if one may.
    next(now, o) {
      if (!this.queue.length || now - this.lastAt < this.gap(o)) return null;
      this.lastAt = now;
      return this.queue.shift();
    }

    clear() {
      this.queue = [];
    }
  }

  // Where an arc or column number is at t (0..1) of its life, below the top
  // of its track (`distance` tall), by `motion`: "down" from the top to the
  // bottom, "rise" from the bottom to the top, "middle" from halfway, damage
  // down and heals (`entry.heal`) up. An arc bulges out to `side` by
  // `curve` and back.
  const pathAt = (t, o, entry) => {
    const dir = o.side === "left" ? -1 : 1;
    const x = o.style === "arc" ? dir * o.curve * Math.sqrt(Math.max(0, Math.sin(Math.PI * t))) : 0;
    const d = o.distance;
    if (o.motion === "rise") return { x, y: d * (1 - t) };
    if (o.motion === "middle") return { x, y: d / 2 + (entry?.heal ? -1 : 1) * (d / 2) * t };
    return { x, y: d * t };
  };

  // An entry's back/front attack labels ("back", "front"), as `position`
  // shows them: "mark" always, "tag" with the other hit labels, "off" never.
  const positionsOf = (entry, o) => {
    if (o.position === "off" || (o.position === "tag" && !o.tags)) return [];
    const out = [];
    if (entry.back) out.push("back");
    if (entry.front) out.push("front");
    return out;
  };

  // CSS's cubic-bezier(x1, y1, x2, y2) as a function of time (0..1): the
  // motion's ease, worked out ahead so the animation itself can be stepped
  // at the chosen frame rate (stepsFor).
  const cubicBezier = (x1, y1, x2, y2) => {
    const at = (a, b, t) => 3 * a * t * (1 - t) ** 2 + 3 * b * t * t * (1 - t) + t ** 3;
    return (x) => {
      if (x <= 0) return 0;
      if (x >= 1) return 1;
      let lo = 0;
      let hi = 1;
      for (let i = 0; i < 30; i++) {
        const mid = (lo + hi) / 2;
        if (at(x1, x2, mid) < x) lo = mid;
        else hi = mid;
      }
      return at(y1, y2, (lo + hi) / 2);
    };
  };

  // How many distinct frames an animation of `ms` shows at `fps`: the page
  // draws no more often than that, however fast the screen refreshes.
  const stepsFor = (ms, fps) => Math.max(2, Math.round((ms / 1000) * fps));

  global.damageNumbersCore = { entriesOf, shown, twoSided, addInto, passes, Hold, Tiers, Release, pathAt, positionsOf, median, cubicBezier, stepsFor };
})(typeof window !== "undefined" ? window : globalThis);
