// titan-webauthn, the isolated world's side (top frame only). Only scripts of this world can
// reach the app's message handler, so neither the page's own scripts nor any frame can call it
// directly; requests come from the top document's events (page.js), and the app takes the
// origin from the web view, not from the request.
(() => {
  const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.titanWebAuthn;
  if (!h) return;
  document.addEventListener("titan-webauthn-request", async (e) => {
    if (typeof e.detail !== "string" || e.detail.length > 262144) return;
    let seq;
    try { seq = JSON.parse(e.detail).seq; } catch { return; }
    let reply;
    try {
      reply = await h.postMessage(e.detail);
    } catch (err) {
      reply = JSON.stringify({ seq, error: { name: "UnknownError", message: String(err) } });
    }
    if (typeof reply === "string" && reply) {
      document.dispatchEvent(new CustomEvent("titan-webauthn-reply", { detail: reply }));
    }
  });
})();
