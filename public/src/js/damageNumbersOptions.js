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
    side: ["left", "right"],
    numbers: ["short", "full"],
    look: ["classic", "clean", "neon", "ink"],
    effects: ["full", "subtle", "off"],
    font: ["meter", "bahnschrift", "impact", "arialBlack", "segoeBlack", "trebuchet", "georgia", "consolas"],
    // Animation frame rate: the page draws at most this often (CPU and GPU
    // in the game's frame time, most of all where WebKitGTK composites in
    // software).
    fps: ["30", "60", "15"],
  };
  const RANGES = {
    distance: [120, 600, 10],
    curve: [10, 200, 5],
    count: [3, 16, 1],
    duration: [0.5, 5, 0.1],
    size: [12, 64, 1],
    critSize: [100, 250, 5],
    bigCritSize: [100, 400, 10],
    bigCritTop: [1, 50, 1],
  };
  const DEFAULTS = {
    // Skills
    merge: true,
    dot: false,
    // Your heals as numbers too (green, with a +): off unless asked for.
    heals: false,
    hidden: [],
    // Display
    style: "arc",
    side: "right",
    distance: 280,
    curve: 50,
    count: 7,
    duration: 1.6,
    icon: true,
    name: false,
    tags: true,
    dps: false,
    numbers: "short",
    // Appearance
    look: "classic",
    size: 26,
    critSize: 150,
    bigCritSize: 230,
    bigCritTop: 10,
    color: "#ffffff",
    critColor: "#ffd23f",
    bigCritColor: "#ff7a1a",
    outline: true,
    effects: "full",
    font: "meter",
    fps: "30",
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
  // The skills whose numbers are heals (shields, absorbs and life drain
  // included, as the meter counts them): 90% or more of their records heal,
  // over 20 or more heals, in 639 saved fights of every class but Fighter
  // (2026-12-03). Settings lists them apart; the preview draws its heals here.
  // The skills that deal damage (half or more of their records, 20 or more):
  // the preview's sample hits come from these, never a heal, a buff or
  // Summon Resurrection. Same fights; none for Fighter yet (the preview then
  // takes the class's listed skills that heal nothing).
  const DAMAGE_FAMILIES = new Set([11010000, 11020000, 11030000, 11040000, 11050000, 11060000, 11080000, 11090000, 11100000, 11170000, 11180000, 11190000, 11200000, 11280000, 11300000, 11340000, 11390000, 11410000, 11420000, 11440000, 11770000, 11800000, 12010000, 12020000, 12030000, 12040000, 12060000, 12090000, 12100000, 12120000, 12240000, 12270000, 12300000, 12310000, 12340000, 12410000, 12440000, 12730000, 13010000, 13030000, 13040000, 13050000, 13060000, 13100000, 13110000, 13120000, 13130000, 13220000, 13270000, 13300000, 13310000, 13340000, 13350000, 13360000, 13380000, 13720000, 13730000, 13770000, 13800000, 14010000, 14020000, 14030000, 14040000, 14050000, 14060000, 14070000, 14080000, 14090000, 14110000, 14130000, 14140000, 14170000, 14330000, 14340000, 14360000, 14380000, 14720000, 14770000, 14780000, 14800000, 15010000, 15030000, 15040000, 15050000, 15060000, 15090000, 15100000, 15200000, 15210000, 15220000, 15250000, 15280000, 15320000, 15330000, 15390000, 15710000, 15730000, 15780000, 15800000, 16000000, 16010000, 16020000, 16030000, 16040000, 16070000, 16100000, 16110000, 16130000, 16140000, 16150000, 16220000, 16240000, 16250000, 16300000, 16330000, 16340000, 16370000, 16730000, 16740000, 16800000, 17010000, 17020000, 17030000, 17040000, 17050000, 17060000, 17070000, 17080000, 17150000, 17300000, 17350000, 17370000, 17400000, 17440000, 17730000, 18010000, 18020000, 18030000, 18040000, 18050000, 18060000, 18080000, 18090000, 18100000, 18150000, 18210000, 18290000, 18300000, 18330000, 18370000, 18390000, 18400000, 18770000, 18800000]);
  const HEAL_FAMILIES = new Set([11110000, 11260000, 11380000, 11720000, 11730000, 12070000, 12110000, 12130000, 12220000, 12230000, 12260000, 12320000, 12350000, 12720000, 12750000, 13080000, 13260000, 13280000, 13710000, 13790000, 14120000, 14260000, 14350000, 14710000, 14790000, 15160000, 15240000, 15410000, 15790000, 16060000, 16120000, 16170000, 16190000, 16200000, 16770000, 16790000, 17090000, 17100000, 17120000, 17160000, 17240000, 17270000, 17290000, 17320000, 17390000, 17420000, 17720000, 17770000, 17800000, 18120000, 18140000, 18160000, 18170000, 18200000, 18240000, 18420000, 18720000, 18730000]);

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
      else if (RANGES[key]) {
        const [min, max] = RANGES[key];
        const n = Number(value);
        out[key] = Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback;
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
  const formatDamage = (n, mode) => {
    const v = Math.max(0, Math.round(Number(n) || 0));
    if (mode === "full") return v.toLocaleString();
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
