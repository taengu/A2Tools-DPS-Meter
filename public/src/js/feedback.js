// Settings → Feedback: a message to the developer through a2tools.app's
// feedback endpoint. The backend sends it (`send_feedback`, feedback.rs):
// what the player typed here, and the meter's version and system. Nothing
// else: no logs, no character names, no account.
(() => {
  // feedback.rs MAX_MESSAGE, the site's limit.
  const MAX_MESSAGE = 4000;

  const section = document.querySelector("#settingsSection-feedback");
  if (!section) return;
  const form = section.querySelector(".feedbackForm");
  const message = section.querySelector(".feedbackMessage");
  const contact = section.querySelector(".feedbackContact");
  const count = section.querySelector(".feedbackCount");
  const send = section.querySelector(".feedbackSendBtn");
  const status = section.querySelector(".feedbackStatus");
  if (!form || !message || !send || !status) return;

  const invoke = window.__TAURI__?.core?.invoke;
  const t = (key, fallback, vars) =>
    vars ? (window.i18n?.format?.(key, vars, fallback) ?? fallback)
         : (window.i18n?.t?.(key, fallback) ?? fallback);

  // Characters as the site counts them (code points), not UTF-16 units.
  const length = (text) => [...text.trim()].length;

  let sending = false;
  // The last state shown, redrawn when the language changes.
  let shown = null;

  const texts = {
    sending: () => t("feedback.sending", "Sending..."),
    sent: () => t("feedback.sent", "Sent. Thank you!"),
    empty: () => t("feedback.empty", "Write a message first."),
    tooLong: () => t("feedback.tooLong", `The message is too long: ${MAX_MESSAGE} characters at most.`, { max: MAX_MESSAGE }),
    contactTooLong: () => t("feedback.contactTooLong", "The contact is too long."),
    rateLimited: () => t("feedback.rateLimited", "That's a lot of feedback for one hour. Please try again a little later."),
    unavailable: () => t("feedback.unavailable", "Feedback can't be received right now. Please try again later."),
    offline: () => t("feedback.offline", "Couldn't reach a2tools.app. Check your connection and try again."),
    invalid: (detail) => detail
      ? t("feedback.invalid", `a2tools.app didn't accept it: ${detail}`, { error: detail })
      : t("feedback.failed", "Couldn't send it. Please try again later.", { error: "" }),
    failed: () => t("feedback.failed", "Couldn't send it. Please try again later."),
  };

  const show = (state, detail = "") => {
    shown = state ? { state, detail } : null;
    status.dataset.state = state || "";
    status.textContent = state ? (texts[state] || texts.failed)(detail) : "";
  };

  const updateCount = () => {
    const n = length(message.value);
    count.textContent = `${n} / ${MAX_MESSAGE}`;
    count.classList.toggle("isOver", n > MAX_MESSAGE);
    send.disabled = sending || n === 0 || n > MAX_MESSAGE;
  };

  message.addEventListener("input", () => {
    updateCount();
    if (shown && shown.state !== "sending") show(null);
  });
  contact?.addEventListener("input", () => {
    if (shown && shown.state !== "sending") show(null);
  });

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (sending) return;
    const n = length(message.value);
    if (n === 0) return show("empty");
    if (n > MAX_MESSAGE) return show("tooLong");
    if (!invoke) return show("failed");
    sending = true;
    updateCount();
    send.classList.add("isBusy");
    show("sending");
    try {
      const result = await invoke("send_feedback", {
        message: message.value,
        contact: contact?.value || "",
      });
      const state = result?.state || "failed";
      show(state, result?.message || "");
      if (state === "sent") {
        message.value = "";
        if (contact) contact.value = "";
      }
    } catch (error) {
      window.uiDebug?.log?.("feedback", { error: String(error) });
      show("failed");
    } finally {
      sending = false;
      send.classList.remove("isBusy");
      updateCount();
    }
  });

  updateCount();
  window.i18n?.onChange?.(() => {
    if (shown) show(shown.state, shown.detail);
  });
})();
