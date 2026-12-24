// Damage Numbers' options (damage_numbers.rs, setting dpsMeter.damageNumbersOptions,
// a JSON object): their defaults and limits, shared by its window
// (damageNumbers.js) and its Settings tab (damageNumbersSettings.js).
(function initDamageNumbersOptions(global) {
  const KEY = "dpsMeter.damageNumbersOptions";
  const ENABLED_KEY = "dpsMeter.damageNumbers";
  // Shared by the windows (same origin): Settings' Preview asks the window to
  // show sample hits until this time (unix ms).
  const PREVIEW_KEY = "dpsMeter.damageNumbersPreviewUntil";
  // The skills the window has seen, for Settings' list of skills to hide.
  // ("2": the first list also took Preview's made-up hits as used.)
  const SEEN_KEY = "dpsMeter.damageNumbersSkillsSeen2";

  const CHOICES = {
    style: ["arc", "column", "single"],
    // How an arc or column number travels: down from the top (as ever),
    // up from the bottom, or out of the middle, damage down and heals up.
    motion: ["down", "rise", "middle"],
    // Back and front attacks: a coloured badge (and an edge on the icon),
    // plain hit labels, or not shown.
    position: ["mark", "tag", "off"],
    side: ["left", "right"],
    numbers: ["short", "full"],
    look: ["classic", "clean", "neon", "ink"],
    effects: ["full", "subtle", "off"],
    font: ["meter", "bahnschrift", "impact", "arialBlack", "segoeBlack", "trebuchet", "georgia", "consolas"],
    // Animation frame rate: the page draws at most this often (CPU and GPU
    // in the game's frame time, most of all where WebKitGTK composites in
    // software).
    fps: ["15", "30", "45", "60"],
    // Hits (after merging) below this much damage, or heals below this
    // much healing, not shown. "0": all.
    minDamage: ["0", "1000", "5000", "10000", "50000", "100000"],
    minHeal: ["0", "500", "2000", "10000"],
    // How long a skill's hits are gathered into one number (ms): "0" those
    // that land together, as ever; longer adds a multi-hit skill's hits.
    mergeWindow: ["0", "250", "500", "1000"],
    // Damage (and healing) over time as one number every so many seconds,
    // or each tick ("0").
    dotEvery: ["0", "2", "3", "5"],
    // Decimals of a short number (12K, 12.3K, 12.34K); "auto" as the game.
    decimals: ["auto", "0", "1", "2"],
    // Which side of the number the icon is on; "auto": after it, before it
    // where numbers line up on the right.
    iconSide: ["auto", "left", "right"],
    outlineWeight: ["thin", "thick"],
    // The crits' font: the numbers' own ("same"), or another.
    critFont: ["same", "meter", "bahnschrift", "impact", "arialBlack", "segoeBlack", "trebuchet", "georgia", "consolas"],
  };
  const RANGES = {
    distance: [120, 600, 10],
    curve: [10, 200, 5],
    // Between the two arcs (yours and those on you), where they start.
    gap: [0, 300, 4],
    count: [3, 16, 1],
    stickySlots: [3, 8, 1],
    duration: [0.5, 5, 0.1],
    size: [12, 64, 1],
    critSize: [100, 250, 5],
    bigCritSize: [100, 400, 10],
    bigCritTop: [1, 50, 1],
    opacity: [30, 100, 5],
  };
  const DEFAULTS = {
    // Skills
    merge: true,
    dot: false,
    // Your hits that missed, as a "Miss" in grey.
    misses: true,
    // Your heals as numbers too (green, with a +): off unless asked for.
    heals: false,
    // Your heals over time (with heals on), and potions and food, which go
    // on the side for you when it shows.
    hots: true,
    potions: false,
    hidden: [],
    minDamage: "0",
    minHeal: "0",
    mergeWindow: "0",
    dotEvery: "0",
    // Display
    style: "arc",
    motion: "down",
    side: "right",
    distance: 280,
    curve: 50,
    // Apart where the two arcs start: 56 px (32 before it could be set).
    gap: 56,
    count: 7,
    duration: 1.6,
    icon: true,
    name: false,
    tags: true,
    position: "mark",
    dps: false,
    numbers: "short",
    decimals: "auto",
    iconSide: "auto",
    // Crits pop and stay in one spot instead of travelling (as MSBT's
    // sticky crits).
    sticky: false,
    stickyDuration: "auto",
    stickySlots: 3,
    // Appearance
    look: "classic",
    size: 26,
    critSize: 150,
    bigCritSize: 230,
    bigCritTop: 10,
    color: "#ffffff",
    critColor: "#ffd23f",
    bigCritColor: "#ff7a1a",
    backColor: "#ff4f9a",
    frontColor: "#4fa8ff",
    outline: true,
    outlineWeight: "thin",
    shadow: false,
    opacity: 100,
    effects: "full",
    font: "meter",
    critFont: "same",
    fps: "30",
    // Hits and heals on you, from others, along a second arc or column on
    // the other side (MSBT's Incoming area).
    incoming: false,
    incomingHits: true,
    incomingDots: true,
    incomingHeals: true,
    incomingHots: true,
    incomingColor: "#ff5a5a",
  };
  const FONTS = {
    meter: '"Rajdhani", "Bahnschrift", "Segoe UI", system-ui, sans-serif',
    bahnschrift: '"Bahnschrift", "DIN Alternate", "Segoe UI", sans-serif',
    impact: 'Impact, "Haettenschweiler", "Arial Narrow Bold", sans-serif',
    arialBlack: '"Arial Black", "Arial Bold", Gadget, sans-serif',
    segoeBlack: '"Segoe UI Black", "Segoe UI", system-ui, sans-serif',
    trebuchet: '"Trebuchet MS", "Lucida Grande", sans-serif',
    georgia: 'Georgia, "Times New Roman", serif',
    consolas: 'Consolas, "Cascadia Mono", "Courier New", monospace',
  };
  const HEX = /^#[0-9a-f]{6}$/i;
  // What a skill does, from the game's own tables (Skill and SkillEffect,
  // TW client 2026-11-11), any variant of it; generated, every class.
  // Deals damage: a Damage effect. The preview's sample hits come from
  // these only, never a heal, a buff or Summon Resurrection.
  const DAMAGE_FAMILIES = new Set([11010000, 11020000, 11030000, 11040000, 11050000, 11060000, 11080000, 11090000, 11100000, 11170000, 11180000, 11190000, 11200000, 11210000, 11240000, 11280000, 11290000, 11300000, 11310000, 11320000, 11330000, 11340000, 11350000, 11360000, 11370000, 11390000, 11400000, 11410000, 11420000, 11430000, 11440000, 11450000, 11460000, 11470000, 11700000, 11770000, 11800000, 12010000, 12020000, 12030000, 12040000, 12060000, 12070000, 12090000, 12100000, 12120000, 12130000, 12220000, 12240000, 12270000, 12300000, 12310000, 12330000, 12340000, 12410000, 12420000, 12430000, 12440000, 12700000, 12730000, 13010000, 13020000, 13030000, 13040000, 13050000, 13060000, 13070000, 13090000, 13100000, 13110000, 13120000, 13130000, 13140000, 13210000, 13220000, 13230000, 13240000, 13250000, 13270000, 13280000, 13300000, 13310000, 13330000, 13340000, 13350000, 13360000, 13380000, 13700000, 13720000, 13770000, 13800000, 14010000, 14020000, 14030000, 14040000, 14050000, 14060000, 14070000, 14080000, 14090000, 14100000, 14110000, 14120000, 14130000, 14140000, 14150000, 14160000, 14170000, 14180000, 14200000, 14230000, 14270000, 14290000, 14300000, 14320000, 14330000, 14340000, 14360000, 14370000, 14380000, 14700000, 14720000, 14770000, 14780000, 14800000, 15010000, 15020000, 15030000, 15040000, 15050000, 15060000, 15080000, 15090000, 15100000, 15110000, 15120000, 15130000, 15150000, 15200000, 15210000, 15220000, 15250000, 15270000, 15280000, 15300000, 15320000, 15330000, 15350000, 15360000, 15390000, 15700000, 15710000, 15730000, 15780000, 15800000, 16000000, 16010000, 16020000, 16030000, 16040000, 16050000, 16060000, 16070000, 16080000, 16100000, 16110000, 16140000, 16150000, 16210000, 16220000, 16230000, 16240000, 16250000, 16260000, 16280000, 16300000, 16330000, 16340000, 16350000, 16370000, 16700000, 16730000, 16740000, 16800000, 17010000, 17020000, 17030000, 17040000, 17050000, 17060000, 17070000, 17080000, 17150000, 17190000, 17280000, 17300000, 17350000, 17370000, 17400000, 17440000, 17700000, 17730000, 18010000, 18020000, 18030000, 18040000, 18050000, 18060000, 18070000, 18080000, 18090000, 18100000, 18130000, 18150000, 18210000, 18220000, 18230000, 18290000, 18300000, 18330000, 18370000, 18390000, 18400000, 18410000, 18700000, 18770000, 18800000, 19010000, 19020000, 19030000, 19040000, 19050000, 19060000, 19070000, 19080000, 19090000, 19100000, 19110000, 19120000, 19150000, 19160000, 19170000, 19180000, 19190000, 19200000, 19210000, 19220000, 19230000, 19240000, 19250000, 19260000, 19270000, 19290000, 19300000, 19310000, 19320000, 19330000, 19370000, 19380000, 19390000, 19420000, 19430000, 19440000, 19460000, 19470000, 19510000, 19520000, 19530000, 19540000, 19550000, 19560000, 19720000, 19780000, 19800000]);
  // Heals: a heal effect (HpHeal, HpHealRatio), and the heals over time,
  // shields and the like the tables give only as effects, as 639 saved
  // fights showed them healing (90% or more of their records, 20 or more)
  // with no damage of their own. Settings lists them apart; the preview
  // draws its heals here.
  const HEAL_FAMILIES = new Set([11110000, 11120000, 11260000, 11270000, 11380000, 11720000, 11730000, 12110000, 12230000, 12250000, 12260000, 12320000, 12350000, 12720000, 12750000, 13080000, 13260000, 13710000, 13790000, 14260000, 14350000, 14710000, 14790000, 15160000, 15240000, 15410000, 15790000, 16120000, 16130000, 16170000, 16190000, 16200000, 16270000, 16310000, 16750000, 16770000, 16790000, 17090000, 17100000, 17120000, 17160000, 17240000, 17270000, 17290000, 17320000, 17390000, 17420000, 17720000, 17770000, 17800000, 18120000, 18140000, 18160000, 18170000, 18200000, 18240000, 18420000, 18440000, 18720000, 18730000, 19350000, 19360000, 19410000, 19450000, 19710000, 19790000]);

  // Any stored value made safe: unknown keys dropped, each value within its
  // choices or range, else its default.
  const normalize = (raw) => {
    let input = raw;
    if (typeof input === "string") {
      try {
        input = JSON.parse(input);
      } catch {
        input = null;
      }
    }
    const src = input && typeof input === "object" ? input : {};
    const out = {};
    for (const [key, fallback] of Object.entries(DEFAULTS)) {
      const value = src[key];
      if (CHOICES[key]) out[key] = CHOICES[key].includes(value) ? value : fallback;
      else if (key === "stickyDuration") {
        out[key] = typeof value === "number" && value >= 0.5 && value <= 5 ? Math.round(value * 10) / 10 : fallback;
      } else if (RANGES[key]) {
        const [min, max] = RANGES[key];
        const n = Number(value);
        out[key] = Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback;
        if (key === "stickySlots") out[key] = Math.round(out[key]);
      } else if (typeof fallback === "boolean") out[key] = typeof value === "boolean" ? value : fallback;
      else if (key === "hidden") {
        out[key] = Array.isArray(value)
          ? [...new Set(value.map(Number).filter((n) => Number.isInteger(n) && n > 0))].slice(0, 500)
          : [];
      } else if (typeof fallback === "string" && fallback.startsWith("#")) out[key] = HEX.test(String(value)) ? String(value) : fallback;
      else out[key] = fallback;
    }
    return out;
  };

  // A skill code as hits carry it (12090243) names its family (12090000),
  // whose icon and name the tables have.
  const family = (code) => {
    const c = Number(code) || 0;
    return c - (c % 10000);
  };

  // 12345 -> "12.3K", 1234567 -> "1.23M" (short), or grouped digits (full).
  // `decimals` "0", "1" or "2" fixes a short number's decimals.
  const formatDamage = (n, mode, decimals = "auto") => {
    const v = Math.max(0, Math.round(Number(n) || 0));
    if (mode === "full") return v.toLocaleString();
    const d = Number(decimals);
    if (decimals !== "auto" && Number.isInteger(d) && d >= 0 && d <= 2) {
      if (v >= 1e9) return `${(v / 1e9).toFixed(d)}B`;
      if (v >= 1e6) return `${(v / 1e6).toFixed(d)}M`;
      if (v >= 1e3) return `${(v / 1e3).toFixed(d)}K`;
      return String(v);
    }
    if (v >= 1e9) return `${(v / 1e9).toFixed(v >= 1e10 ? 1 : 2)}B`;
    if (v >= 1e6) return `${(v / 1e6).toFixed(v >= 1e7 ? 1 : 2)}M`;
    if (v >= 1e3) return `${(v / 1e3).toFixed(1)}K`;
    return String(v);
  };

  global.damageNumbersOptions = {
    KEY, ENABLED_KEY, PREVIEW_KEY, SEEN_KEY, CHOICES, RANGES, DEFAULTS, FONTS, HEAL_FAMILIES, DAMAGE_FAMILIES,
    normalize, family, formatDamage,
  };
})(typeof window !== "undefined" ? window : globalThis);
