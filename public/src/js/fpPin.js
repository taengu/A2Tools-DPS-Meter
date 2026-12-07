// The flight power pin's page (fp-pin.html): the backend's flight-power
// updates as big text, counted on between them. The maximum comes from the
// update, or the one the meter keeps per character (core.js, fpMaxLast).
// With the footer menu's "Detailed flight timer" on, it shows the way of
// flying too, and what the flight power there is lasts in the other ways.
(() => {
  const pin = document.querySelector(".pin");
  const timeEl = document.querySelector(".time");
  const detail = document.querySelector(".detail");
  const detailTime = document.querySelector(".detailTime");
  const detailMode = document.querySelector(".detailMode");
  const detailOf = document.querySelector(".detailOf");
  const detailFill = document.querySelector(".detailFill");
  const detailOthers = document.querySelector(".detailOthers");
  const invoke = window.__TAURI__?.core?.invoke;
  const DETAILED_KEY = "dpsMeter.fpDetailed";
  const LANGUAGE_KEY = "dpsMeter.language";
  let fp = null;
  const smooth = window.fpSmoother();

  const stored = (key) => {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  };

  const maxOf = (reading) => {
    if (Number(reading?.max) > 0) return Number(reading.max);
    try {
      const saved = JSON.parse(localStorage.getItem("dpsMeter.fpMaxLast") || "{}") || {};
      return Number(saved[String(reading?.name ?? "").trim()]) || 0;
    } catch {
      return 0;
    }
  };

  // The detailed layout's words, in the meter's language.
  let words = {};
  const t = (key, fallback) => (typeof words[key] === "string" ? words[key] : fallback);
  const MODE_WORDS = {
    forward: "Forward",
    glide: "Glide",
    sprint: "Sprint",
    flying: "Flying",
    refilling: "Refilling",
  };
  const loadWords = async (language) => {
    try {
      const response = await fetch(`/i18n/ui/${encodeURIComponent(language || "en")}.json`);
      words = (await response.json())?.fpPin || {};
      document.documentElement.lang = language || "en";
    } catch {
      words = {};
    }
    render();
  };

  const setDetailed = (on) => document.body.classList.toggle("isDetailed", !!on);
  setDetailed(stored(DETAILED_KEY) === "true");

  // Whether the window shows anything, told to the meter on change: an empty
  // pin lets clicks and drags through to the windows under it (#204).
  let toldShown = null;
  const tellShown = (shown) => {
    if (shown === toldShown) return;
    toldShown = shown;
    invoke?.("fp_pin_shown", { shown }).catch(() => {});
  };

  const setText = (el, text) => {
    if (el.textContent !== text) el.textContent = text;
  };

  const renderDetail = (left) => {
    const d = window.fpDetail(left, fp?.ratePerS);
    if (!d) return;
    const seconds = (ms) => window.fpSecondsText(ms, t("seconds", "{n} s"));
    // The time big, its unit ("s", "초", "秒") smaller.
    const big = seconds(d.ms);
    if (detailTime.dataset.text !== big) {
      detailTime.dataset.text = big;
      const sec = String(Math.ceil(Math.max(0, d.ms) / 1000));
      const at = big.indexOf(sec);
      const unit = (text) => {
        const span = document.createElement("span");
        span.className = "detailUnit";
        span.textContent = text;
        return span;
      };
      if (d.ms >= 60_000 || at < 0) detailTime.replaceChildren(big);
      else detailTime.replaceChildren(...[big.slice(0, at) && unit(big.slice(0, at)), sec, big.slice(at + sec.length) && unit(big.slice(at + sec.length))].filter(Boolean));
    }
    setText(detailMode, t(d.mode, MODE_WORDS[d.mode] || d.mode));
    setText(detailOf, d.fullMs > 0 ? t("of", "of {time}").replace("{time}", seconds(d.fullMs)) : "");
    detailFill.style.width = `${Math.round(d.ratio * 1000) / 10}%`;
    const others = d.others.map((o) => `${t(o.mode, MODE_WORDS[o.mode])} ${seconds(o.ms)}`);
    const key = others.join("\n");
    if (detailOthers.dataset.key !== key) {
      detailOthers.dataset.key = key;
      detailOthers.replaceChildren(...others.map((text) => {
        const span = document.createElement("span");
        span.textContent = text;
        return span;
      }));
    }
    setClass(detail, "isDraining", left.draining);
  };

  // A class set only when it changes: setting one to what it already is
  // still counts as a change to the page, and the 10-a-second render made
  // 10 style checks a second for nothing (measured 2026-12-08).
  const setClass = (el, name, on) => {
    if (el.classList.contains(name) !== !!on) el.classList.toggle(name, !!on);
  };

  const render = () => {
    const left = smooth(window.fpTime(fp, maxOf(fp)));
    if (!left) {
      setClass(pin, "isShown", false);
      setClass(detail, "isShown", false);
      // Nothing to show, but the layout being edited: a stand-in to place.
      const editing = document.body.classList.contains("layoutEditing");
      if (editing && !timeEl.textContent) timeEl.textContent = "FP";
      if (editing && !detailTime.textContent) detailTime.textContent = "FP";
      tellShown(editing);
      return;
    }
    tellShown(true);
    const text = window.fpTimeText(left.ms);
    if (timeEl.textContent !== text) timeEl.textContent = text;
    setClass(pin, "isDraining", left.draining);
    setClass(pin, "isShown", true);
    if (document.body.classList.contains("isDetailed")) renderDetail(left);
    setClass(detail, "isShown", true);
  };

  window.__TAURI__?.event?.listen?.("flight-power", (event) => {
    fp = event.payload;
    render();
  });
  setInterval(render, 100);
  window.__TAURI__?.event?.listen?.("layout-editing", (event) => {
    document.body.classList.toggle("layoutEditing", !!event.payload);
    render();
  });
  // The option and the language, changed in the meter (app.rs set_setting).
  window.__TAURI__?.event?.listen?.("setting-changed", (event) => {
    const key = event?.payload?.key;
    const value = String(event?.payload?.value ?? "");
    if (key === DETAILED_KEY) {
      setDetailed(value === "true");
      render();
    }
    if (key === LANGUAGE_KEY) loadWords(value);
  });
  loadWords(stored(LANGUAGE_KEY));

  document.addEventListener("mousedown", (event) => {
    if (event.button === 0) invoke?.("fp_pin_drag").catch(() => {});
  });
})();
