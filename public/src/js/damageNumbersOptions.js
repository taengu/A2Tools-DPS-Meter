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
    KEY, ENABLED_KEY, PREVIEW_KEY, SEEN_KEY, CHOICES, RANGES, DEFAULTS, FONTS,
    normalize, family, formatDamage,
  };
})(typeof window !== "undefined" ? window : globalThis);
