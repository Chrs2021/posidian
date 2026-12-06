// titan-webauthn, the page's side (the page's own world, top frame only): navigator.credentials
// for public-key credentials. It asks the isolated world's script (bridge.js) through events on
// the document, which only scripts of this document can send; that script asks the app, which
// takes the origin from the web view itself. Buffers travel as base64url strings.
(() => {
  if (!window.isSecureContext || window.__titanWebAuthn) return;
  Object.defineProperty(window, "__titanWebAuthn", { value: true });

  const bytes = (v) => {
    if (v instanceof ArrayBuffer) return new Uint8Array(v);
    if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
    throw new TypeError("expected a BufferSource");
  };
  const b64u = (v) => {
    let s = "";
    for (const x of bytes(v)) s += String.fromCharCode(x);
    return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  };
  const unb64u = (s) => {
    s = s.replace(/-/g, "+").replace(/_/g, "/");
    while (s.length % 4) s += "=";
    const bin = atob(s);
    const b = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) b[i] = bin.charCodeAt(i);
    return b.buffer;
  };
  const creds = (list) => (list || []).map((c) => ({ type: c.type, id: b64u(c.id), transports: c.transports }));

  // the options as JSON, buffers base64url
  const encode = (kind, o) => {
    const out = Object.assign({}, o);
    delete out.signal;
    out.challenge = b64u(o.challenge);
    if (kind === "create") {
      out.user = Object.assign({}, o.user, { id: b64u(o.user.id) });
      out.excludeCredentials = creds(o.excludeCredentials);
    } else {
      out.allowCredentials = creds(o.allowCredentials);
    }
    delete out.extensions;
    if (o.extensions && o.extensions.credProps) out.extensions = { credProps: true };
    return out;
  };

  class AuthenticatorResponse {}
  class AuthenticatorAttestationResponse extends AuthenticatorResponse {}
  class AuthenticatorAssertionResponse extends AuthenticatorResponse {}
  class PublicKeyCredential {
    static isUserVerifyingPlatformAuthenticatorAvailable() { return Promise.resolve(false); }
    static isConditionalMediationAvailable() { return Promise.resolve(false); }
    static getClientCapabilities() {
      return Promise.resolve({ conditionalCreate: false, conditionalGet: false, hybridTransport: false,
        passkeyPlatformAuthenticator: false, userVerifyingPlatformAuthenticator: false, relatedOrigins: false });
    }
    getClientExtensionResults() { return Object.assign({}, this._ext); }
    toJSON() { return JSON.parse(JSON.stringify(this._json)); }
  }

  const build = (r) => {
    const c = Object.create(PublicKeyCredential.prototype);
    const resp = r.response;
    let response;
    if (resp.attestationObject) {
      response = Object.create(AuthenticatorAttestationResponse.prototype);
      const ad = unb64u(resp.authenticatorData);
      const pk = resp.publicKey ? unb64u(resp.publicKey) : null;
      Object.assign(response, {
        attestationObject: unb64u(resp.attestationObject),
        getAuthenticatorData: () => ad.slice(0),
        getPublicKey: () => (pk ? pk.slice(0) : null),
        getPublicKeyAlgorithm: () => resp.publicKeyAlgorithm,
        getTransports: () => resp.transports.slice(),
      });
    } else {
      response = Object.create(AuthenticatorAssertionResponse.prototype);
      Object.assign(response, {
        authenticatorData: unb64u(resp.authenticatorData),
        signature: unb64u(resp.signature),
        userHandle: resp.userHandle ? unb64u(resp.userHandle) : null,
      });
    }
    response.clientDataJSON = unb64u(resp.clientDataJSON);
    Object.assign(c, {
      id: r.id, rawId: unb64u(r.rawId), type: r.type,
      authenticatorAttachment: r.authenticatorAttachment, response,
      _ext: r.clientExtensionResults || {}, _json: r,
    });
    for (const k of ["_ext", "_json"]) Object.defineProperty(c, k, { enumerable: false });
    return c;
  };

  let seq = 0;
  const pending = new Map();
  const send = (msg) => document.dispatchEvent(new CustomEvent("titan-webauthn-request", { detail: JSON.stringify(msg) }));
  document.addEventListener("titan-webauthn-reply", (e) => {
    if (typeof e.detail !== "string") return;
    let r;
    try { r = JSON.parse(e.detail); } catch { return; }
    const p = pending.get(r.seq);
    if (!p) return;
    pending.delete(r.seq);
    if (r.error) p.reject(new DOMException(r.error.message, r.error.name));
    else p.resolve(build(r.result));
  });

  const call = (kind, options) => new Promise((resolve, reject) => {
    const signal = options && options.signal;
    if (signal && signal.aborted) return reject(signal.reason || new DOMException("aborted", "AbortError"));
    let pk;
    try { pk = encode(kind, options.publicKey); } catch (err) { return reject(err); }
    const id = ++seq;
    pending.set(id, { resolve, reject });
    if (signal) signal.addEventListener("abort", () => {
      if (!pending.has(id)) return;
      pending.delete(id);
      send({ seq: id, type: "cancel" });
      reject(signal.reason || new DOMException("aborted", "AbortError"));
    });
    send({ seq: id, type: kind, publicKey: pk });
  });

  const native = navigator.credentials;
  const container = {
    create(o) { return o && o.publicKey ? call("create", o) : native ? native.create(o) : Promise.reject(new DOMException("not supported", "NotSupportedError")); },
    get(o) {
      // conditional mediation (passkey autofill) isn't offered: such a request just waits, as
      // in a browser without it, until the page aborts it; no prompt, no key asked
      if (o && o.publicKey && o.mediation === "conditional") {
        return new Promise((_, reject) => {
          if (o.signal) o.signal.addEventListener("abort", () => reject(o.signal.reason || new DOMException("aborted", "AbortError")));
        });
      }
      return o && o.publicKey ? call("get", o) : native ? native.get(o) : Promise.reject(new DOMException("not supported", "NotSupportedError"));
    },
    store(c) { return native ? native.store(c) : Promise.reject(new DOMException("not supported", "NotSupportedError")); },
    preventSilentAccess() { return native ? native.preventSilentAccess() : Promise.resolve(); },
  };
  Object.defineProperty(Navigator.prototype, "credentials", { get: () => container, configurable: true });
  for (const [k, v] of Object.entries({ PublicKeyCredential, AuthenticatorResponse, AuthenticatorAttestationResponse, AuthenticatorAssertionResponse })) {
    Object.defineProperty(window, k, { value: v, writable: true, configurable: true });
  }
})();
