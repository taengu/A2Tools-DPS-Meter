// Settings → Damage Numbers (damage_numbers.rs): on or off, then its options
// in three tabs, Skills, Display and Appearance, all kept in one setting as
// JSON (damageNumbersOptions.js). Built here rather than in index.html: the
// controls follow from the options' table.
(() => {
  const O = window.damageNumbersOptions;
  const root = document.querySelector(".dnSettings");
  if (!O || !root) return;
  const bridge = () => window.javaBridge;
  const i18n = window.i18n;
  const t = (key, fallback) => i18n?.t?.(`settings.damageNumbers.${key}`, fallback) ?? fallback;

  const read = () => O.normalize(bridge()?.getSetting?.(O.KEY));
  let o = read();
  const save = () => bridge()?.setSetting?.(O.KEY, JSON.stringify(o));
  let tab = "display";

  // Labels in English, as fallbacks for the translations.
  const LABELS = {
    merge: ["One number per cast", "A skill's hits that land together show as one number."],
    dot: ["Damage over time", "Show the ticks of damage-over-time skills, smaller and fainter."],
    heals: ["Your heals", "Your heals as green numbers too, shields and life drain included. Off by default."],
    style: ["Style", "Arc: numbers fall along a curve. Column: straight down. Single: one number at a time, in place."],
    motion: ["Motion", "Top to bottom: numbers start at the top and fall. Bottom to top: they start low and rise. From the middle: they appear halfway, damage falling and healing rising."],
    side: ["Curve towards", "Which way an arc bulges."],
    distance: ["Distance", "How far a number travels in its life."],
    curve: ["Curve", "How far an arc bulges out."],
    gap: ["Gap between the arcs", "How far apart your numbers and those on you start."],
    count: ["Numbers at once", "At most this many on screen. Hits that come faster wait their turn, the weakest dropped."],
    duration: ["Show time", "How long a number stays. Big crits stay a little longer."],
    icon: ["Skill icon", ""],
    name: ["Skill name", ""],
    tags: ["Hit labels", "Crit, Back, Perfect, Double hit and the hit count under each number."],
    position: ["Back and front attacks", "Mark: back and front attacks as coloured badges, the skill icon edged in the same colour. Labels: in colour with the other hit labels. Off: not shown."],
    dps: ["Your DPS", "Your damage per second above the numbers, since your first hit after a pause."],
    numbers: ["Numbers", ""],
    look: ["Look", ""],
    size: ["Size", ""],
    critSize: ["Crit size", "How much bigger a crit is than a normal hit."],
    bigCritSize: ["Big crit size", "How much bigger a big crit is than a normal hit."],
    bigCritTop: ["Big crits: top hits", "A crit among your best hits of late, by this share, is a big crit."],
    color: ["Colour", ""],
    critColor: ["Crit colour", ""],
    bigCritColor: ["Big crit colour", ""],
    backColor: ["Back attack colour", ""],
    frontColor: ["Front attack colour", ""],
    outline: ["Outline", "A dark edge, so numbers read over bright effects."],
    effects: ["Effects", "The pop, shake and flash as numbers appear. Off: numbers just show and fade."],
    font: ["Font", ""],
    fps: ["Animation frame rate", "Lower uses less CPU and GPU while numbers move, in bigger steps."],
    minDamage: ["Hide damage below", "Numbers smaller than this aren't shown (after a skill's hits add up)."],
    minHeal: ["Hide healing below", "Heals smaller than this aren't shown."],
    mergeWindow: ["Gather hits for", "Together: a skill's hits that land at once make one number. Longer: its hits within that time do too, so a multi-hit skill shows one total."],
    dotEvery: ["Over time, show every", "Each tick, or the ticks of a damage- or healing-over-time skill added up and shown every few seconds."],
    sticky: ["Sticky crits", "Crits pop near the top and stay in place, then fade, instead of travelling."],
    stickyDuration: ["Sticky crit duration", "When every slot is taken, more crits travel."],
    stickySlots: ["Sticky crit slots", ""],
    iconSide: ["Icon side", "Which side of the number the skill icon is on. Auto: after it, before it when numbers line up on the right."],
    decimals: ["Decimals", "How many decimals short numbers have. Auto: as the game shows them."],
    opacity: ["Opacity", "How solid the numbers are: lower lets more of the game show through."],
    outlineWeight: ["Outline weight", ""],
    shadow: ["Shadow", "A soft shadow under each number, its icon and labels."],
    critFont: ["Crit font", "Crits in another font, or the same as the other numbers."],
    incoming: ["Damage and healing on you", "Hits you take and heals others give you, along a second arc on the other side, curving the other way."],
    incomingHits: ["Hits on you", "Monsters' and players' hits."],
    incomingDots: ["Damage over time on you", "Each tick of poison, bleeding and the like, or added up as \"Over time, show every\" says."],
    incomingHeals: ["Heals on you", "Party members' heals on you, in green."],
    incomingHots: ["Heals over time on you", "Party members' heals over time on you, in green."],
    hots: ["Your heals over time", "The ticks of your heals over time, with your heals."],
    misses: ["Missed hits", "Your hits that missed show as a grey Miss."],
    potions: ["Potions and food", "Your potions', serums' and food's healing, in green: on the side for you when it shows."],
    incomingColor: ["Damage taken colour", ""],
  };
  const CHOICE_LABELS = {
    style: { arc: "Arc", column: "Column", single: "Single" },
    motion: { down: "Top to bottom", rise: "Bottom to top", middle: "From the middle" },
    position: { mark: "Mark", tag: "Labels", off: "Off" },
    side: { right: "Right", left: "Left" },
    numbers: { short: "Short (12.3K)", full: "Full (12,345)" },
    look: { classic: "Classic", clean: "Clean", neon: "Neon", ink: "Ink" },
    effects: { full: "Full", subtle: "Subtle", off: "Off" },
    fps: { 15: "15 fps", 30: "30 fps", 45: "45 fps", 60: "60 fps" },
    minDamage: { 0: "Show all", 1000: "1K", 5000: "5K", 10000: "10K", 50000: "50K", 100000: "100K" },
    minHeal: { 0: "Show all", 500: "500", 2000: "2K", 10000: "10K" },
    mergeWindow: { 0: "Together", 250: "0.25 s", 500: "0.5 s", 1000: "1 s" },
    dotEvery: { 0: "Each tick", 2: "2 s", 3: "3 s", 5: "5 s" },
    iconSide: { auto: "Auto", left: "Left", right: "Right" },
    decimals: { auto: "Auto", 0: "12K", 1: "12.3K", 2: "12.34K" },
    outlineWeight: { thin: "Thin", thick: "Thick" },
    font: {
      meter: "Meter", bahnschrift: "Bahnschrift", impact: "Impact", arialBlack: "Arial Black",
      segoeBlack: "Segoe UI Black", trebuchet: "Trebuchet", georgia: "Georgia", consolas: "Consolas",
    },
  };
  // The crit font's choices: "Same" and the fonts, by the fonts' names.
  CHOICE_LABELS.critFont = { same: "Same", ...CHOICE_LABELS.font };
  const UNITS = { distance: "px", curve: "px", gap: "px", size: "px", critSize: "%", bigCritSize: "%", bigCritTop: "%", duration: "s", opacity: "%" };
  const TABS = {
    skills: ["#yours", "dot", "misses", "heals", "hots", "potions", "#onYou", "incoming", "incomingHits", "incomingDots", "incomingHeals", "incomingHots",
      "#combine", "merge", "mergeWindow", "dotEvery", "minDamage", "minHeal", "#shown", "hiddenList"],
    display: ["#motion", "style", "motion", "side", "distance", "curve", "gap", "count", "duration", "sticky", "stickyDuration", "stickySlots",
      "#onEach", "icon", "iconSide", "name", "tags", "position", "dps",
      "#format", "numbers", "decimals"],
    appearance: ["#theme", "look", "effects", "fps", "opacity",
      "#size", "size", "critSize", "bigCritSize", "bigCritTop",
      "#colours", "colorGrid",
      "#text", "outline", "outlineWeight", "shadow", "font", "critFont"],
  };
  // Shown only where they apply.
  const appliesTo = {
    side: () => o.style === "arc",
    curve: () => o.style === "arc",
    // Only with both sides: yours and those on you.
    gap: () => onYou(),
    distance: () => o.style !== "single",
    count: () => o.style !== "single",
    motion: () => o.style !== "single",
    backColor: () => o.position !== "off",
    frontColor: () => o.position !== "off",
    mergeWindow: () => o.merge,
    dotEvery: () => o.dot || (o.heals && o.hots) || (onYou() && (o.incomingDots || o.incomingHots)),
    minHeal: () => o.heals || o.potions || (onYou() && (o.incomingHeals || o.incomingHots)),
    hots: () => o.heals,
    "#onYou": () => o.style !== "single",
    incoming: () => o.style !== "single",
    incomingHits: () => onYou(),
    incomingDots: () => onYou(),
    incomingHeals: () => onYou(),
    incomingHots: () => onYou(),
    incomingColor: () => o.incoming && o.style !== "single",
    sticky: () => o.style !== "single",
    stickyDuration: () => appliesTo.sticky() && o.sticky,
    stickySlots: () => appliesTo.stickyDuration(),
    iconSide: () => o.icon,
    decimals: () => o.numbers === "short",
    outlineWeight: () => o.outline,
  };

  const onYou = () => o.incoming && o.style !== "single";
  // Headings between each tab's groups.
  const HEADINGS = {
    "#yours": ["groups.yours", "Your numbers"], "#onYou": ["groups.onYou", "On you"], "#combine": ["groups.combine", "Adding up and hiding"],
    "#motion": ["groups.motion", "Movement"], "#onEach": ["groups.onEach", "On each number"], "#format": ["groups.format", "Number format"],
    "#theme": ["groups.theme", "Theme"], "#size": ["groups.size", "Size"], "#colours": ["groups.colours", "Colours"], "#text": ["groups.text", "Text"], "#shown": ["groups.shown", "Skills shown"],
  };
  // The colours, together in one grid (each under its name).
  const COLOURS = ["color", "critColor", "bigCritColor", "backColor", "frontColor", "incomingColor"];
  // Choices with many options: the label above, the options across the row.
  const WIDE = new Set(["font", "critFont"]);
  const headingRow = (key) => {
    const h = document.createElement("div");
    h.className = "dnSkillGroup dnGroupHead";
    h.textContent = t(HEADINGS[key][0], HEADINGS[key][1]);
    return h;
  };

  const label = (key) => t(`${key}.label`, LABELS[key]?.[0] || key);
  const tip = (key) => t(`${key}.tip`, LABELS[key]?.[1] || "");

  const labelEl = (key) => {
    const el = document.createElement("span");
    el.className = "settingsLabel";
    el.textContent = label(key);
    const hint = tip(key);
    if (hint) el.title = hint;
    return el;
  };

  const toggleRow = (key) => {
    const row = document.createElement("label");
    row.className = "settingsToggle";
    const text = labelEl(key);
    text.classList.add("settingsToggleLabel");
    const control = document.createElement("span");
    control.className = "settingsToggleControl";
    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = !!o[key];
    box.addEventListener("change", () => {
      o[key] = box.checked;
      save();
      // Rows shown only with this one on (or off) come and go.
      if (DEPENDS.has(key)) render();
    });
    const track = document.createElement("span");
    track.className = "settingsToggleTrack";
    track.setAttribute("aria-hidden", "true");
    control.append(box, track);
    row.append(text, control);
    return row;
  };
  // Toggles other rows depend on (appliesTo).
  const DEPENDS = new Set(["sticky", "merge", "dot", "heals", "hots", "potions", "icon", "outline", "incoming", "incomingDots", "incomingHeals", "incomingHots"]);

  const choiceRow = (key) => {
    const row = document.createElement("div");
    row.className = "settingsRow dnRow";
    const group = document.createElement("div");
    group.className = "dnSeg";
    group.setAttribute("role", "radiogroup");
    for (const value of O.CHOICES[key]) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "dnSegBtn";
      btn.setAttribute("role", "radio");
      btn.setAttribute("aria-checked", String(o[key] === value));
      btn.classList.toggle("isActive", o[key] === value);
      btn.textContent = t(`${key}.options.${value}`, CHOICE_LABELS[key]?.[value] || value);
      if (key === "font" || (key === "critFont" && value !== "same")) btn.style.fontFamily = O.FONTS[value];
      btn.addEventListener("click", () => {
        o[key] = value;
        save();
        render();
      });
      group.appendChild(btn);
    }
    row.append(labelEl(key), group);
    return row;
  };

  const rangeRow = (key) => {
    const [min, max, step] = O.RANGES[key];
    const row = document.createElement("div");
    row.className = "settingsRow dnRow";
    const wrap = document.createElement("div");
    wrap.className = "dnRange";
    const input = document.createElement("input");
    input.type = "range";
    Object.assign(input, { min, max, step, value: o[key] });
    const out = document.createElement("span");
    out.className = "dnRangeValue";
    const show = () => {
      const v = Number(input.value);
      out.textContent = `${key === "duration" ? v.toFixed(1) : v}${UNITS[key] ? ` ${UNITS[key]}` : ""}`;
    };
    show();
    input.addEventListener("input", show);
    input.addEventListener("change", () => {
      o[key] = Number(input.value);
      save();
    });
    wrap.append(input, out);
    row.append(labelEl(key), wrap);
    return row;
  };

  const colorGrid = () => {
    const keys = COLOURS.filter((key) => !appliesTo[key] || appliesTo[key]());
    const grid = document.createElement("div");
    grid.className = "settingsRow dnColorGrid";
    for (const key of keys) {
      const cell = document.createElement("label");
      cell.className = "dnSwatch";
      const input = document.createElement("input");
      input.type = "color";
      input.className = "dnColor";
      input.value = o[key];
      input.addEventListener("change", () => {
        o[key] = input.value;
        save();
      });
      const name = document.createElement("span");
      name.textContent = label(key);
      const why = tip(key);
      if (why) cell.title = why;
      cell.append(input, name);
      grid.appendChild(cell);
    }
    return grid;
  };

  const colorRow = (key) => {
    const row = document.createElement("div");
    row.className = "settingsRow dnRow";
    const input = document.createElement("input");
    input.type = "color";
    input.className = "dnColor";
    input.value = o[key];
    input.addEventListener("change", () => {
      o[key] = input.value;
      save();
    });
    row.append(labelEl(key), input);
    return row;
  };

  // Skills to hide, a tab per class: each class's skills from the meter's
  // skill names (a family is a code ending in 0000, its first two digits
  // the class), in the game's order, actives then passives and the rest,
  // each with a switch (off hides its numbers). Opens on your class.
  const CLASSES = [
    [11, "검성"], [12, "수호성"], [13, "살성"], [14, "궁성"], [15, "마도성"],
    [16, "정령성"], [17, "치유성"], [18, "호법성"], [19, "권성"],
  ];
  let families = null; // prefix -> [family, ...]
  let skillClass = null;
  // Skill names in the meter's language, loaded here: Settings leaves the
  // game's dictionaries out of its own start (i18n.js, uiOnly), so
  // i18n.getSkillName has none in this window.
  const namesByLang = new Map();
  const loadNames = async (lang) => {
    if (namesByLang.has(lang)) return namesByLang.get(lang);
    let names = {};
    try {
      names = await (await fetch(`./i18n/skills/${lang}.json`, { cache: "force-cache" })).json();
    } catch {
      names = {};
    }
    namesByLang.set(lang, names);
    return names;
  };
  let names = { now: {}, en: {} };
  const skillNameOf = (family) =>
    names.now[String(family)] || names.en[String(family)] || i18n?.getSkillName?.(family, "") || `#${family}`;
  const loadFamilies = async () => {
    const lang = i18n?.getLanguage?.() || "en";
    names = { en: await loadNames("en"), now: lang === "en" ? {} : await loadNames(lang) };
    if (families) return families;
    families = new Map();
    try {
      const names = namesByLang.get("en");
      for (const code of Object.keys(names)) {
        if (!/^1[1-9]\d{6}$/.test(code)) continue;
        const family = Number(code) - (Number(code) % 10000);
        const prefix = Math.floor(family / 1e6);
        if (!families.has(prefix)) families.set(prefix, new Set());
        if (names[String(family)]) families.get(prefix).add(family);
      }
      for (const [k, v] of families) families.set(k, [...v].sort((a, b) => a - b));
    } catch {
      // no list without the names file
    }
    return families;
  };
  const seenFamilies = () => {
    try {
      return new Set(JSON.parse(localStorage.getItem(O.SEEN_KEY) || "[]").map((x) => Number(x[0])).filter(Boolean));
    } catch {
      return new Set();
    }
  };

  const skillRow = (family, used) => {
    const row = document.createElement("label");
    row.className = "settingsToggle dnSkill";
    const name = document.createElement("span");
    name.className = "settingsToggleLabel settingsLabel dnSkillName";
    const img = document.createElement("img");
    img.className = "dnSkillIcon";
    img.alt = "";
    img.loading = "lazy";
    img.referrerPolicy = "no-referrer";
    img.addEventListener("error", () => window.skillIcons?.handleImgError?.(img));
    window.skillIcons?.applyIconToImage?.(img, { code: family });
    const text = document.createElement("span");
    text.textContent = skillNameOf(family);
    name.append(img, text);
    if (used) {
      const mark = document.createElement("span");
      mark.className = "dnSkillUsed";
      mark.textContent = t("hidden.used", "used");
      name.appendChild(mark);
    }
    const control = document.createElement("span");
    control.className = "settingsToggleControl";
    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = !o.hidden.includes(family);
    box.addEventListener("change", () => {
      o.hidden = box.checked ? o.hidden.filter((f) => f !== family) : [...o.hidden, family];
      save();
    });
    const track = document.createElement("span");
    track.className = "settingsToggleTrack";
    track.setAttribute("aria-hidden", "true");
    control.append(box, track);
    row.append(name, control);
    return row;
  };

  const hiddenList = () => {
    const box = document.createElement("div");
    box.className = "dnSkills";
    const head = document.createElement("div");
    head.className = "settingsHint";
    head.textContent = t("hidden.hint", "Turn a skill off to hide its numbers. Skills you've used while Floating Numbers was on are marked.");
    const tabs = document.createElement("div");
    tabs.className = "dnClassTabs";
    tabs.setAttribute("role", "tablist");
    const list = document.createElement("div");
    list.className = "dnSkillList";
    box.append(head, tabs, list);

    const fill = async () => {
      const all = await loadFamilies();
      const seen = seenFamilies();
      for (const btn of tabs.children) btn.classList.toggle("isActive", Number(btn.dataset.prefix) === skillClass);
      const mine = all.get(skillClass) || [];
      const group = (title, items) => {
        if (!items.length) return [];
        const h = document.createElement("div");
        h.className = "dnSkillGroup";
        h.textContent = title;
        return [h, ...items.map((f) => skillRow(f, seen.has(f)))];
      };
      // The family's 3rd-4th digits: under 70 the class's skills, from 70 its
      // passives, stigma and the like.
      // By what each skill does (damageNumbersOptions.js, from the game's
      // tables): damage, healing, and the rest (buffs, passives, summons).
      const damage = mine.filter((f) => O.DAMAGE_FAMILIES.has(f));
      const heal = mine.filter((f) => O.HEAL_FAMILIES.has(f));
      const other = mine.filter((f) => !O.DAMAGE_FAMILIES.has(f) && !O.HEAL_FAMILIES.has(f));
      const rows = [
        ...group(t("hidden.active", "Damage"), damage),
        ...group(t("hidden.healing", "Healing"), heal),
        ...group(t("hidden.other", "Other"), other),
      ];
      if (!rows.length) {
        const none = document.createElement("div");
        none.className = "settingsHint";
        none.textContent = t("hidden.none", "No skills listed for this class.");
        rows.push(none);
      }
      list.replaceChildren(...rows);
    };

    for (const [prefix, key] of CLASSES) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "dnTab dnClassTab";
      btn.dataset.prefix = String(prefix);
      btn.setAttribute("role", "tab");
      // The class's icon (./assets/<key>.png, as the meter's rows), its name
      // beside it.
      const icon = document.createElement("img");
      icon.className = "dnClassIcon";
      icon.src = `./assets/${key}.png`;
      icon.alt = "";
      icon.addEventListener("error", () => icon.remove());
      const label = document.createElement("span");
      label.textContent = i18n?.getClassName?.(key) || key;
      btn.title = label.textContent;
      btn.append(icon, label);
      btn.addEventListener("click", () => {
        skillClass = prefix;
        fill();
      });
      tabs.appendChild(btn);
    }
    (async () => {
      if (skillClass === null) {
        let mine = null;
        try {
          mine = await window.__TAURI__?.core?.invoke?.("damage_numbers_class");
        } catch {
          mine = null;
        }
        if (!(mine >= 11 && mine <= 19)) {
          // Unknown: the class whose skills were used most, else the first.
          const counts = new Map();
          for (const f of seenFamilies()) {
            const p = Math.floor(f / 1e6);
            if (p >= 11 && p <= 19) counts.set(p, (counts.get(p) || 0) + 1);
          }
          mine = [...counts].sort((a, b) => b[1] - a[1])[0]?.[0] ?? 11;
        }
        skillClass = mine;
      }
      fill();
    })();
    return box;
  };

  const stickyDurationRow = () => {
    const row = document.createElement("label");
    row.className = "settingsRow dnRow";
    const select = document.createElement("select");
    select.add(new Option(t("stickyDuration.options.auto", "Auto"), "auto"));
    for (let tenths = 5; tenths <= 50; tenths++) {
      const seconds = tenths / 10;
      select.add(new Option(`${seconds.toLocaleString(i18n?.getLanguage?.() || undefined)} s`, seconds));
    }
    select.value = String(o.stickyDuration);
    select.addEventListener("change", () => {
      o.stickyDuration = select.value === "auto" ? "auto" : Number(select.value);
      save();
    });
    row.append(labelEl("stickyDuration"), select);
    return row;
  };

  const rowFor = (key) => {
    if (key === "hiddenList") return hiddenList();
    if (key === "colorGrid") return colorGrid();
    if (appliesTo[key] && !appliesTo[key]()) return null;
    if (key === "stickyDuration") return stickyDurationRow();
    if (HEADINGS[key]) return headingRow(key);
    if (O.CHOICES[key]) {
      const row = choiceRow(key);
      if (WIDE.has(key)) row.classList.add("dnWide");
      return row;
    }
    if (O.RANGES[key]) return rangeRow(key);
    if (typeof O.DEFAULTS[key] === "boolean") return toggleRow(key);
    if (String(O.DEFAULTS[key]).startsWith("#")) return colorRow(key);
    return null;
  };

  const body = root.querySelector(".dnSettingsBody");
  const tabs = [...root.querySelectorAll(".dnTab")];
  const enabled = root.querySelector(".dnEnabledCheckbox");

  const render = () => {
    o = read();
    for (const btn of tabs) {
      const on = btn.dataset.tab === tab;
      btn.classList.toggle("isActive", on);
      btn.setAttribute("aria-selected", String(on));
    }
    body.replaceChildren(...TABS[tab].map(rowFor).filter(Boolean));
  };

  for (const btn of tabs) {
    btn.addEventListener("click", () => {
      tab = btn.dataset.tab;
      render();
    });
  }
  enabled.checked = bridge()?.getSetting?.(O.ENABLED_KEY) === "true";
  enabled.addEventListener("change", () => bridge()?.setSetting?.(O.ENABLED_KEY, enabled.checked ? "true" : "false"));
  root.querySelector(".dnPreview")?.addEventListener("click", () => {
    if (!enabled.checked) {
      enabled.checked = true;
      bridge()?.setSetting?.(O.ENABLED_KEY, "true");
    }
    // Every Damage Numbers page, OBS's copy too (damage_numbers_preview);
    // the shared storage as well, for a window that missed the event.
    window.__TAURI__?.core?.invoke?.("damage_numbers_preview").catch(() => {});
    try {
      localStorage.setItem(O.PREVIEW_KEY, String(Date.now() + 10000));
    } catch {
      // the event is enough
    }
  });
  // The layout editor; where the desktop places the windows itself (native
  // Wayland but KDE's) it is refused, and the button says so rather than
  // doing nothing.
  const place = root.querySelector(".dnPlace");
  place?.addEventListener("click", () => {
    Promise.resolve(window.__TAURI__?.core?.invoke?.("layout_edit_start")).catch(() => {
      const why = i18n?.t?.("settings.editLayoutUnsupported",
        "This desktop places the meter's windows itself, so the layout can't be edited here.")
        ?? "This desktop places the meter's windows itself, so the layout can't be edited here.";
      place.disabled = true;
      place.title = why;
      let note = place.parentElement?.querySelector(".dnPlaceNote");
      if (!note && place.parentElement) {
        note = document.createElement("div");
        note.className = "dnPlaceNote settingsHint";
        place.insertAdjacentElement("afterend", note);
      }
      if (note) note.textContent = why;
    });
  });
  root.querySelector(".dnReset")?.addEventListener("click", () => {
    const hidden = o.hidden;
    o = { ...O.normalize(null), hidden };
    save();
    render();
  });

  // Settings load after the page (a2SettingsReady), and another window can
  // change them: draw again with what is stored.
  window.__TAURI__?.event?.listen?.("setting-changed", (event) => {
    const key = event.payload?.key;
    if (key === O.ENABLED_KEY) enabled.checked = event.payload.value === "true";
  });
  document.addEventListener("settingsSectionShown", (event) => {
    if (event.detail === "damageNumbers") {
      enabled.checked = bridge()?.getSetting?.(O.ENABLED_KEY) === "true";
      render();
    }
  });
  i18n?.onChange?.(() => render());
  Promise.resolve(window.a2SettingsReady).then(render, render);
})();
