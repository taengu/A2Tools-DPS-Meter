// Flight power, for the footer's FP timer and the FP pin: the backend's last
// reading (capture/flight_power.rs, in hundredths) carried on to now.
// In flight: the flight time left at the drain seen. Otherwise: the time
// until full. Null when there is nothing to show (full, or the maximum not
// known yet).
window.fpTime = (fp, max) => {
  if (!fp || typeof fp.current !== "number" || !(max > 0)) return null;
  const since = Math.max(0, Date.now() - Number(fp.atMs || 0));
  // Readings come several a second in the air: one this old means you landed.
  // A glide whose fall the refill (still going in the air) about cancels
  // out is no countdown: the time to full shows instead.
  const drain = Number(fp.drainPerS) || 0;
  if (fp.flying && since < 1500 && drain >= 200) {
    const now = Math.max(0, fp.current - (drain * since) / 1000);
    return { draining: true, ms: (now / drain) * 1000, now, max, drain };
  }
  const rate = Number(fp.ratePerS) || 0;
  if (!(rate > 0)) return null;
  const now = Math.min(max, fp.current + (rate * since) / 1000);
  const ms = ((max - now) / rate) * 1000;
  return ms < 500 ? null : { draining: false, ms, now, max };
};

window.fpTimeText = (ms) => {
  const sec = Math.ceil(Math.max(0, ms) / 1000);
  return `${Math.floor(sec / 60)}:${String(sec % 60).padStart(2, "0")}`;
};

// What the FP timer shows: it counts down at real time, one second a second.
// A change in how fast FP goes (gliding, flying, taking off, landing, a Wind
// Serum) shows at once; within one way of flying, each fresh reading only
// nudges it, so the refill's +40 a second and a packet's timing don't make
// the seconds skip back and forth.
window.fpSmoother = () => {
  let shown = null;
  return (left) => {
    const now = Date.now();
    if (!left) {
      shown = null;
      return null;
    }
    const changed = !shown
      || shown.draining !== left.draining
      || (left.draining && Math.abs(left.drain - shown.drain) > shown.drain * 0.08);
    let ms;
    if (changed) {
      ms = left.ms;
    } else {
      const elapsed = Math.max(0, now - shown.at);
      ms = shown.ms - elapsed;
      const off = left.ms - ms;
      if (Math.abs(off) > 3000) ms = left.ms;
      else ms += off * Math.min(1, elapsed / 2500);
    }
    shown = { draining: left.draining, drain: left.drain, ms: Math.max(0, ms), at: now };
    return { ...left, ms: shown.ms };
  };
};

// The detailed flight timer's ways of flying, by what each drains a second
// (hundredths, as the backend's drainPerS):
// - glide 7500: the game's GlobalSetting table, fp_point_glide_normal_cost
//   and fp_point_glide_boost_cost 7500; captures: steps of 750 ten a second.
// - forward 10000 and sprint 15000: captures only (steps of 1000 and 1500
//   ten a second, 2026-12-01 to 12-03). The table's fp_point_fly_cost 2500
//   and fp_point_flying_sprint_cost 5000 fit them (2500 a quarter second,
//   5000 more a second sprinting) but give no unit.
// Hovering drains as flying forward does, so the two read as one. A dash
// (a second of 2500 steps) and taking off are bursts the backend leaves out
// of the drain. A drain off every rate (a flight-cost cut: steps of 600 and
// 1200 were seen) shows as "flying".
window.FP_MODES = [
  { id: "forward", perS: 10_000 },
  { id: "glide", perS: 7_500 },
  { id: "sprint", perS: 15_000 },
];

window.fpModeOf = (drainPerS) => {
  const drain = Number(drainPerS) || 0;
  if (!(drain > 0)) return null;
  return window.FP_MODES.find((mode) => Math.abs(drain - mode.perS) <= mode.perS * 0.06) || null;
};

// What the detailed timer shows, from fpTime's (smoothed) reading: the way
// of flying (or refilling), what a full gauge lasts that way, the gauge's
// share, and how long the FP there is now lasts in each other way.
window.fpDetail = (left, refillPerS) => {
  if (!left || !(left.max > 0)) return null;
  const now = Math.max(0, Math.min(left.max, Number(left.now) || 0));
  const lasts = (perS) => (now / perS) * 1000;
  let mode;
  let fullMs;
  let others;
  if (left.draining) {
    const known = window.fpModeOf(left.drain);
    mode = known ? known.id : "flying";
    fullMs = (left.max / (known ? known.perS : left.drain)) * 1000;
    others = window.FP_MODES.filter((m) => m !== known);
  } else {
    const rate = Number(refillPerS) || 0;
    mode = "refilling";
    fullMs = rate > 0 ? (left.max / rate) * 1000 : 0;
    others = window.FP_MODES;
  }
  return {
    mode,
    ms: left.ms,
    fullMs,
    ratio: now / left.max,
    others: others.map((m) => ({ mode: m.id, ms: lasts(m.perS) })),
  };
};

// Whole seconds, as the detailed timer shows them ("19 s"); minutes past one.
window.fpSecondsText = (ms, template = "{n} s") => {
  const sec = Math.ceil(Math.max(0, ms) / 1000);
  return sec >= 60 ? window.fpTimeText(ms) : template.replace("{n}", String(sec));
};
