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
    style: ["Style", "Arc: numbers fall along a curve. Column: straight down. Single: one number at a time, in place."],
    side: ["Curve towards", "Which way an arc bulges."],
    distance: ["Distance", "How far a number travels in its life."],
    curve: ["Curve", "How far an arc bulges out."],
    count: ["Numbers at once", "At most this many on screen. Hits that come faster wait their turn, the weakest dropped."],
    duration: ["Show time", "How long a number stays. Big crits stay a little longer."],
    icon: ["Skill icon", ""],
    name: ["Skill name", ""],
    tags: ["Hit labels", "Crit, Back, Perfect, Double hit and the hit count under each number."],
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
    outline: ["Outline", "A dark edge, so numbers read over bright effects."],
    effects: ["Effects", "The pop, shake and flash as numbers appear. Off: numbers just show and fade."],
    font: ["Font", ""],
    fps: ["Animation frame rate", "Lower uses less CPU and GPU while numbers move, in bigger steps."],
  };
  const CHOICE_LABELS = {
    style: { arc: "Arc", column: "Column", single: "Single" },
    side: { right: "Right", left: "Left" },
    numbers: { short: "Short (12.3K)", full: "Full (12,345)" },
    look: { classic: "Classic", clean: "Clean", neon: "Neon", ink: "Ink" },
    effects: { full: "Full", subtle: "Subtle", off: "Off" },
    fps: { 15: "15 fps", 30: "30 fps", 60: "60 fps" },
    font: {
      meter: "Meter", bahnschrift: "Bahnschrift", impact: "Impact", arialBlack: "Arial Black",
      segoeBlack: "Segoe UI Black", trebuchet: "Trebuchet", georgia: "Georgia", consolas: "Consolas",
    },
  };
  const UNITS = { distance: "px", curve: "px", size: "px", critSize: "%", bigCritSize: "%", bigCritTop: "%", duration: "s" };
  const TABS = {
    skills: ["merge", "dot", "hiddenList"],
    display: ["style", "side", "distance", "curve", "count", "duration", "icon", "name", "tags", "dps", "numbers"],
    appearance: ["look", "size", "critSize", "bigCritSize", "bigCritTop", "color", "critColor", "bigCritColor", "outline", "effects", "fps", "font"],
  };
  // Shown only where they apply.
  const appliesTo = {
    side: () => o.style === "arc",
    curve: () => o.style === "arc",
    distance: () => o.style !== "single",
    count: () => o.style !== "single",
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
    });
    const track = document.createElement("span");
    track.className = "settingsToggleTrack";
    track.setAttribute("aria-hidden", "true");
    control.append(box, track);
    row.append(text, control);
    return row;
  };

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
      if (key === "font") btn.style.fontFamily = O.FONTS[value];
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

  // The skills Damage Numbers has seen, most recent first, each with a
  // switch: off hides its numbers.
  const hiddenList = () => {
    const box = document.createElement("div");
    box.className = "dnSkills";
    const head = document.createElement("div");
    head.className = "settingsHint";
    head.textContent = t("hidden.hint", "Skills you've used while Damage Numbers was on. Turn one off to hide its numbers.");
    box.appendChild(head);
    let seen = [];
    try {
      seen = JSON.parse(localStorage.getItem(O.SEEN_KEY) || "[]").map((x) => Number(x[0])).filter(Boolean);
    } catch {
      seen = [];
    }
    for (const family of o.hidden) if (!seen.includes(family)) seen.push(family);
    if (!seen.length) {
      const none = document.createElement("div");
      none.className = "settingsHint";
      none.textContent = t("hidden.none", "None yet: use your skills with Damage Numbers on.");
      box.appendChild(none);
      return box;
    }
    for (const family of seen) {
      const row = document.createElement("label");
      row.className = "settingsToggle dnSkill";
      const name = document.createElement("span");
      name.className = "settingsToggleLabel settingsLabel dnSkillName";
      const img = document.createElement("img");
      img.className = "dnSkillIcon";
      img.alt = "";
      img.referrerPolicy = "no-referrer";
      img.addEventListener("error", () => window.skillIcons?.handleImgError?.(img));
      window.skillIcons?.applyIconToImage?.(img, { code: family });
      const text = document.createElement("span");
      text.textContent = i18n?.getSkillName?.(family, "") || `#${family}`;
      name.append(img, text);
      const control = document.createElement("span");
      control.className = "settingsToggleControl";
      const boxEl = document.createElement("input");
      boxEl.type = "checkbox";
      boxEl.checked = !o.hidden.includes(family);
      boxEl.addEventListener("change", () => {
        o.hidden = boxEl.checked ? o.hidden.filter((f) => f !== family) : [...o.hidden, family];
        save();
      });
      const track = document.createElement("span");
      track.className = "settingsToggleTrack";
      track.setAttribute("aria-hidden", "true");
      control.append(boxEl, track);
      row.append(name, control);
      box.appendChild(row);
    }
    return box;
  };

  const rowFor = (key) => {
    if (key === "hiddenList") return hiddenList();
    if (appliesTo[key] && !appliesTo[key]()) return null;
    if (O.CHOICES[key]) return choiceRow(key);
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
    try {
      localStorage.setItem(O.PREVIEW_KEY, String(Date.now() + 10000));
    } catch {
      // no preview without storage
    }
  });
  root.querySelector(".dnPlace")?.addEventListener("click", () => {
    window.__TAURI__?.core?.invoke?.("layout_edit_start").catch(() => {});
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
