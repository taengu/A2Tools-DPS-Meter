const createI18n = ({
  defaultLanguage = "en",
  storageKey = "dpsMeter.language",
  supportedLanguages = [
    "en", "de", "es", "fr", "ja", "ko", "pt", "ru", "tr", "zh-Hant", "zh-Hans",
  ],
} = {}) => {
  let currentLanguage = defaultLanguage;
  let loadedLanguage = null;
  let pendingLoad = null;
  let languageRequest = 0;
  let uiStrings = {};
  let skillStrings = {};
  let npcStrings = {};
  // Instances whose bosses carry levels of their own (getNpcLevel); built on
  // first use from the NPC table.
  let multiTierDungeons = null;
  let dungeonStrings = {};
  const listeners = new Set();

  const safeGetStorage = (key) => {
    try {
      const bridgeValue = window.javaBridge?.getSetting?.(key);
      if (bridgeValue !== undefined && bridgeValue !== null) {
        return bridgeValue;
      }
    } catch {
      // ignore
    }
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  };

  const safeSetStorage = (key, value) => {
    try {
      window.javaBridge?.setSetting?.(key, value);
    } catch {
      // ignore
    }
    try {
      localStorage.setItem(key, value);
    } catch {
      // ignore
    }
  };

  const normalizeLanguage = (lang) =>
    supportedLanguages.includes(lang) ? lang : defaultLanguage;

  const resolveUrl = (path) => {
    try {
      return new URL(path, document.baseURI || window.location.href).toString();
    } catch {
      return path;
    }
  };

  const parseJsonText = (text) => {
    if (typeof text !== "string") return {};
    try {
      const parsed = JSON.parse(text);
      return parsed && typeof parsed === "object" ? parsed : {};
    } catch {
      return {};
    }
  };

  const normalizeBridgePath = (path) => {
    if (!path) return "/";
    const trimmed = path.startsWith("./") ? path.slice(2) : path;
    return trimmed.startsWith("/") ? trimmed : `/${trimmed}`;
  };

  const loadJsonFromBridge = (path) => {
    const raw = window.javaBridge?.readResource?.(normalizeBridgePath(path));
    return parseJsonText(raw);
  };

  const loadJson = async (path) => {
    const url = resolveUrl(path);
    try {
      const res = await fetch(url, { cache: "no-store" });
      if (res.ok || res.status === 0) {
        const buffer = await res.arrayBuffer();
        const text = new TextDecoder("utf-8").decode(buffer);
        const data = parseJsonText(text);
        if (Object.keys(data).length) return data;
      }
    } catch {
      // ignore and fall back
    }

    const xhrText = await new Promise((resolve) => {
      try {
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url, true);
        xhr.responseType = "arraybuffer";
        xhr.onload = () => {
          if (xhr.status && xhr.status !== 200) {
            resolve(null);
            return;
          }
          if (!xhr.response) {
            resolve("");
            return;
          }
          try {
            const decoded = new TextDecoder("utf-8").decode(xhr.response);
            resolve(decoded);
          } catch {
            resolve("");
          }
        };
        xhr.onerror = () => resolve(null);
        xhr.send();
      } catch {
        resolve(null);
      }
    });

    if (xhrText) {
      const parsed = parseJsonText(xhrText);
      if (Object.keys(parsed).length) return parsed;
    }

    return loadJsonFromBridge(path);
  };

  const resolveKey = (obj, key) => {
    if (!obj || !key) return undefined;
    return key.split(".").reduce((acc, part) => (acc ? acc[part] : undefined), obj);
  };

  const t = (key, fallback = "") => {
    const value = resolveKey(uiStrings, key);
    if (typeof value === "string") return value;
    return fallback;
  };

  const format = (key, vars = {}, fallback = "") => {
    const template = t(key, fallback);
    if (!template) return fallback;
    return template.replace(/\{(\w+)\}/g, (_, varKey) => {
      const replacement = vars[varKey];
      return replacement === undefined || replacement === null ? "" : String(replacement);
    });
  };

  const getSkillName = (code, fallback = "") => {
    const value = skillStrings?.[String(code)];
    if (typeof value === "string" && value.trim()) return value;
    // Theostone DOT codes: 7-digit codes (3000000-3099999) map to 8-digit IDs (code*10+1)
    const num = Number(code);
    if (num >= 3000000 && num <= 3099999) {
      const tsValue = skillStrings?.[String(num * 10 + 1)];
      if (typeof tsValue === "string" && tsValue.trim()) return tsValue;
    }
    return fallback;
  };

  const getNpcName = (id, fallback = "") => {
    const value = npcStrings?.[String(id)];
    if (typeof value === "string" && value.trim()) return value;
    if (value && typeof value === "object") {
      const name = value?.name;
      if (typeof name === "string" && name.trim()) return name;
    }
    return fallback;
  };

  // A boss's own level, in the table's language ("Level 2", "2단계"), when
  // its instance has several: Nightmare is one instance whose bosses come in
  // ten levels, a code each (Gatekeeper Pinopi 2980040-2980049). Elsewhere a
  // boss's tier is the instance's, which the dungeon label already says.
  const getNpcLevel = (id) => {
    const npc = npcStrings?.[String(id)];
    if (!npc || typeof npc !== "object" || !npc.tier || !npc.dungeonId) return "";
    if (!multiTierDungeons) {
      const tiers = new Map();
      for (const value of Object.values(npcStrings || {})) {
        if (!value || typeof value !== "object" || !value.tier || !value.dungeonId) continue;
        if (!tiers.has(value.dungeonId)) tiers.set(value.dungeonId, new Set());
        tiers.get(value.dungeonId).add(value.tier);
      }
      multiTierDungeons = new Set([...tiers].filter(([, set]) => set.size > 1).map(([d]) => d));
    }
    return multiTierDungeons.has(npc.dungeonId) ? String(npc.tier) : "";
  };

  const CLASS_KEYS = {
    "검성": "GLADIATOR",
    "수호성": "TEMPLAR",
    "궁성": "RANGER",
    "살성": "ASSASSIN",
    "마도성": "SORCERER",
    "치유성": "CLERIC",
    "정령성": "ELEMENTALIST",
    "호법성": "CHANTER",
    "권성": "FIGHTER",
  };

  const getClassName = (job) => {
    if (!job) return "";
    return Object.hasOwn(CLASS_KEYS, job) ? t("classes." + CLASS_KEYS[job], job) : String(job);
  };

  // Retained rows need their class labels refreshed even when combat data
  // did not change. History's existing data-tip stays its only tooltip.
  const setClassTooltip = (element, job) => {
    if (!element) return "";
    const label = job === "Unknown" ? "" : getClassName(job);
    const custom = element.hasAttribute("data-tip");
    const icon = custom ? element.querySelector("img") : element;
    if (label) {
      if (element.dataset.classTooltip !== job) element.dataset.classTooltip = job;
      const attribute = custom ? "data-tip" : "title";
      if (element.getAttribute(attribute) !== label) element.setAttribute(attribute, label);
    } else {
      element.removeAttribute("data-class-tooltip");
      element.removeAttribute("title");
      if (custom) element.removeAttribute("data-tip");
    }
    if (icon?.tagName === "IMG" && icon.alt !== label) icon.alt = label;
    return label;
  };

  const applyTranslations = () => {
    document.querySelectorAll("[data-class-tooltip]").forEach((el) => setClassTooltip(el, el.dataset.classTooltip));
    document.querySelectorAll("[data-class-name]").forEach((el) => { el.textContent = getClassName(el.dataset.className); });

    document.querySelectorAll("[data-i18n]").forEach((el) => {
      const key = el.dataset.i18n;
      const text = t(key, el.textContent ?? "");
      if (text) el.textContent = text;
    });

    document.querySelectorAll("[data-i18n-tip]").forEach((el) => {
      const key = el.dataset.i18nTip;
      const text = t(key, el.getAttribute("data-tip") ?? "");
      if (text) el.setAttribute("data-tip", text);
    });

    // Native tooltips, for windows without the meter's own (data-tip) one.
    document.querySelectorAll("[data-i18n-title]").forEach((el) => {
      const key = el.dataset.i18nTitle;
      const text = t(key, el.getAttribute("title") ?? "");
      if (text) el.setAttribute("title", text);
    });

    document.querySelectorAll("[data-i18n-placeholder]").forEach((el) => {
      const key = el.dataset.i18nPlaceholder;
      const text = t(key, el.getAttribute("placeholder") ?? "");
      if (text) el.setAttribute("placeholder", text);
    });

    document.querySelectorAll("[data-i18n-aria-label]").forEach((el) => {
      const key = el.dataset.i18nAriaLabel;
      const text = t(key, el.getAttribute("aria-label") ?? "");
      if (text) el.setAttribute("aria-label", text);
    });
  };

  const applyLanguage = () => {
    document.documentElement.setAttribute("lang", currentLanguage);
    applyTranslations();
    listeners.forEach((listener) => listener(currentLanguage));
  };

  // getLanguage() reports the requested language at once; the latest request
  // wins when an older dictionary load finishes after it.
  const setLanguage = async (lang, { persist = true } = {}) => {
    const next = normalizeLanguage(lang || defaultLanguage);
    currentLanguage = next;

    if (persist) {
      safeSetStorage(storageKey, next);
    }

    if (pendingLoad?.language === next) return pendingLoad.promise;
    const request = ++languageRequest;
    pendingLoad = null;
    if (loadedLanguage === next) {
      // Same language: re-apply to the current DOM without reloading.
      applyLanguage();
      return;
    }
    const localized = async (kind) => {
      const strings = await loadJson(`./i18n/${kind}/${next}.json`);
      return Object.keys(strings).length || next === "en"
        ? strings : loadJson(`./i18n/${kind}/en.json`);
    };
    // Settings has no combat names. Do not put the megabyte-sized game
    // dictionaries (or missing dungeon-locale fallbacks) on its startup path.
    const uiOnly = window.A2_VIEW === "settings";
    const promise = Promise.all([
      localized("ui"),
      uiOnly ? {} : localized("skills"),
      uiOnly ? {} : localized("npcs"),
      uiOnly ? {} : localized("dungeons"),
    ]).then(([ui, skills, npcs, dungeons]) => {
      if (request !== languageRequest) return;
      pendingLoad = null;
      loadedLanguage = next;
      uiStrings = ui || {};
      skillStrings = skills || {};
      npcStrings = npcs || {};
      multiTierDungeons = null;
      dungeonStrings = dungeons || {};
      applyLanguage();
    }, (error) => {
      if (request === languageRequest) pendingLoad = null;
      throw error;
    });
    pendingLoad = { language: next, promise };
    return promise;
  };

  // Buff and debuff names (i18n/abnormals), loaded the first time Details
  // shows buffs, not at startup. There are none in Chinese: those read the
  // English ones, and say so (`native: false`) so a caller can prefer the
  // applying skill's Chinese name.
  const ABNORMAL_LANGUAGES = ["de", "en", "es", "fr", "ja", "ko", "pt", "ru"];
  const abnormalLoads = new Map();
  const loadAbnormalNames = () => {
    const native = ABNORMAL_LANGUAGES.includes(currentLanguage);
    const lang = native ? currentLanguage : "en";
    if (!abnormalLoads.has(lang)) {
      abnormalLoads.set(lang, loadJson(`./i18n/abnormals/${lang}.json`).then((names) =>
        Object.keys(names).length || lang === "en" ? names : loadJson("./i18n/abnormals/en.json")));
    }
    return abnormalLoads.get(lang).then((names) => ({ names, native }));
  };

  // A game-data update was just put in place (the meter's game_data.rs
  // serves its files at the same paths): the dictionaries read again, in the
  // language shown, and the buff names on their next use.
  const reloadGameData = () => {
    abnormalLoads.clear();
    if (!loadedLanguage) return pendingLoad?.promise;
    loadedLanguage = null;
    return setLanguage(currentLanguage, { persist: false });
  };
  window.__TAURI__?.event?.listen?.("game-data-updated", () => {
    Promise.resolve(reloadGameData()).catch(() => {});
  });

  const init = async () => {
    // The backend preference wins over stale localStorage on a newly opened window.
    if (window.A2_VIEW === "settings") await window.a2SettingsReady;
    const stored = safeGetStorage(storageKey);
    await setLanguage(stored || defaultLanguage, { persist: false });
  };

  const onChange = (listener) => {
    listeners.add(listener);
    return () => listeners.delete(listener);
  };

  // The instance's tier ({ key: "hard", label: "Hard" }), or null when it is
  // not known. An instance id's last digit is its tier, as on a2tools.app:
  // Krao Cave is 600001-600004, Ferocious Horn Den 600091-600093. 1, 2 and 3
  // are Exploration, Conquest Normal and Conquest Hard; a dungeon with nine
  // ids (Deus Research Base, Shattered Arkanis) has levels instead; the older
  // dungeons' fourth id is not named yet.
  // The numbered tier the NPC table gives an instance's bosses ("Stage 1",
  // "1단계": Transcendence; a number in every language), when they all
  // agree; built once per language. Unnumbered tiers (Conquest [Normal],
  // Exploration, Ordeal) are what the dungeon table already says.
  //
  // The stage is the tier's place among the instance's (by its name across
  // ids: Shattered Arkanis is 60006x and 610062), not the table's number:
  // the game lists Deus Research Base and Shattered Arkanis as Stages 1-4,
  // which the table numbers 1, 3, 6, 9 (the internal name suffix,
  // DeusCenter_G_06). Where it numbers them 1-4 already, nothing changes. The number in the table's own wording is replaced, so
  // "Stage 9" reads "Stage 4", "9단계" "4단계".
  let dungeonTiers = null;
  let dungeonTiersFrom = null;
  const npcTierOfDungeon = (dungeonId) => {
    if (dungeonTiersFrom !== npcStrings || !dungeonTiers?.names) {
      dungeonTiersFrom = npcStrings;
      const found = new Map();
      for (const value of Object.values(npcStrings || {})) {
        if (!value || typeof value !== "object" || !value.tier || !value.dungeonId || !/\d/.test(String(value.tier))) continue;
        const key = Number(value.dungeonId);
        if (!found.has(key)) found.set(key, new Set());
        found.get(key).add(String(value.tier));
      }
      const single = new Map([...found].filter(([, tiers]) => tiers.size === 1).map(([key, tiers]) => [key, [...tiers][0]]));
      // Each instance's stage numbers, in order.
      const nameOf = (id) => dungeonStrings?.[String(id)]?.name || `#${id - (id % 10)}`;
      const numbers = new Map();
      for (const [id, tier] of single) {
        const name = nameOf(id);
        if (!numbers.has(name)) numbers.set(name, new Set());
        numbers.get(name).add(Number(tier.match(/\d+/)[0]));
      }
      const order = new Map([...numbers].map(([name, set]) => [name, [...set].sort((a, b) => a - b)]));
      // Only where the table's numbers pass 4 (no instance has more than four
      // stages: Dungeon.json): Deus and Arkanis' 1/3/6/9. Elsewhere they are
      // the stages already, and a stage missing from the table (Noiran's
      // Hidden Legacy's 2) mustn't move the others down.
      dungeonTiers = new Map([...single].map(([id, tier]) => {
        const sorted = order.get(nameOf(id));
        if (sorted[sorted.length - 1] <= 4) return [id, tier];
        const rank = sorted.indexOf(Number(tier.match(/\d+/)[0])) + 1;
        return [id, tier.replace(/\d+/, String(rank))];
      }));
      dungeonTiers.names = !!dungeonStrings && Object.keys(dungeonStrings).length > 0;
    }
    return dungeonTiers.get(Number(dungeonId)) || "";
  };

  // Transcendence stages the game renumbered, by region and from when. The
  // NPC table's stages are the numbers before, so fights from before (and
  // other regions' fights) read as they always did. Global's Season 2 patch
  // (2026-12-16) moved Submerged Life Temple's and Mirror of Scarlet Desire's
  // Stage 1 (SunkenTemple_G_01, MirrorHeart_G_01) and Deus Research Base's
  // and Shattered Arkanis' Stages 1 and 3 (_G_01, _G_06) out of their
  // dungeon's group (Dungeon.json DungeonGroupName): the rest moved down,
  // 2-4 to 1-3 and 2, 4 to 1, 2. Korea's and Taiwan's client still had all
  // four (2026-11-11); their entry goes here once they renumber. `since` is
  // the day's start (UTC): the maintenance ended by 10:48 UTC.
  const STAGE_RENUMBERING = [
    {
      region: "global",
      since: Date.UTC(2026, 11, 16),
      stages: {
        600055: 1, 610052: 2, // Deus Research Base
        600065: 1, 610062: 2, // Shattered Arkanis
        610011: 1, 610012: 2, 610013: 3, // Submerged Life Temple
        610021: 1, 610022: 2, 610023: 3, // Mirror of Scarlet Desire
      },
    },
  ];
  // A server's region: Korea and Taiwan's ids are 10xx and 20xx, Global's
  // second digit names its region (1304 Europe). "" for no server.
  const regionOfServer = (server) => {
    const id = Number(server) || 0;
    if (!id) return "";
    return Math.floor(id / 100) % 10 === 0 ? "kr-tw" : "global";
  };
  // The character playing now (core.js), for what is shown live.
  let currentServer = 0;
  const setCurrentServer = (server) => {
    currentServer = Number(server) || 0;
  };
  // `tier` ("Stage 2", "2단계") as the game numbered the instance at `at`
  // (ms; now when not given) on `server` (the character playing now when not
  // given; 0: not known, the table's number).
  const stageAt = (id, tier, { at, server } = {}) => {
    const when = Number(at) > 0 ? Number(at) : Date.now();
    const region = regionOfServer(server === undefined || server === null ? currentServer : server);
    for (const period of STAGE_RENUMBERING) {
      if (period.region !== region || when < period.since) continue;
      const stage = period.stages[id];
      if (stage) return tier.replace(/\d+/, String(stage));
    }
    return tier;
  };

  // A family (ids differing in the last digit) any of whose instances the
  // NPC table gives a stage (Transcendence). Its last digit is no
  // difficulty there.
  const tieredFamily = (group) => {
    npcTierOfDungeon(0);
    for (const id of dungeonTiers.keys()) if (id - (id % 10) === group) return true;
    return false;
  };

  // `when`: { at, server } of the fight (see stageAt); live by default.
  const getDungeonDifficulty = (dungeonId, when = {}) => {
    const id = Number(dungeonId) || 0;
    const entry = dungeonStrings?.[String(id)];
    if (!entry) return null;
    const n = id % 10;
    const group = id - n;
    // The stage the instance's bosses have in the NPC table ("Stage 1"),
    // when it has one. The last digit misled for Transcendence: 600063
    // (Shattered Arkanis, Stage 1) showed Level 3, 610011 (Submerged Life
    // Temple, Stage 2) Exploration.
    const tier = npcTierOfDungeon(id);
    if (tier) return { key: "level", label: stageAt(id, tier, when) };
    // Another instance of the family has a tier: so would this one, it's
    // just not in the table. Name alone, rather than a guess.
    if (tieredFamily(group)) return null;
    const size = Object.keys(dungeonStrings).filter((k) => Number(k) - (Number(k) % 10) === group).length;
    if (size >= 9) return null;
    const key = entry.difficulty || { 1: "exploration", 2: "normal", 3: "hard" }[n];
    const label = key ? t(`dungeon.difficulty.${key}`, "") : "";
    return label ? { key, label } : null;
  };

  // "Ferocious Horn Den (Hard)" for the instance the party roster reports, or
  // the name alone where the tier is not known.
  // The dungeon's name alone, or "" when the table has no entry for the id.
  const getDungeonName = (dungeonId) => {
    const entry = dungeonStrings?.[String(Number(dungeonId) || 0)];
    return entry?.name ? String(entry.name) : "";
  };

  // The category the NPC table gives a boss ("Nightmare"), for instances the
  // dungeon table does not name.
  const getNpcCategory = (id) => {
    const npc = npcStrings?.[String(id)];
    return npc && typeof npc === "object" && npc.category ? String(npc.category) : "";
  };

  const getDungeonLabel = (dungeonId, when = {}) => {
    const entry = dungeonStrings?.[String(dungeonId)];
    if (!entry || !entry.name) return "";
    const tier = getDungeonDifficulty(dungeonId, when);
    return tier ? `${entry.name} (${tier.label})` : entry.name;
  };

  return {
    init,
    setLanguage,
    t,
    format,
    getSkillName,
    getClassName,
    setClassTooltip,
    getNpcName,
    getNpcLevel,
    loadAbnormalNames,
    reloadGameData,
    getDungeonLabel,
    getDungeonName,
    getNpcCategory,
    getDungeonDifficulty,
    setCurrentServer,
    getLanguage: () => currentLanguage,
    onChange,
  };
};

window.i18n = createI18n();
