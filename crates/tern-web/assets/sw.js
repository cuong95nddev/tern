// Tern's service worker: the page opens as an app (from the home screen,
// even while Tern can't be reached: it then says so), and shows the
// notifications the server pushes (see push.rs) while the page is closed.
"use strict";

const CACHE = "tern-shell-2";
const SHELL = [
  "/",
  "/app.js",
  "/chat.js",
  "/template.js",
  "/style.css",
  "/manifest.json",
  "/icon-192.png",
  "/vendor/xterm.js",
  "/vendor/xterm.css",
  "/vendor/addon-unicode11.js",
  "/vendor/addon-webgl.js",
];
// Asked of the server each time: never from the cache.
const LIVE = ["/ws", "/session", "/pair", "/push/"];

self.addEventListener("install", (e) => {
  e.waitUntil(caches.open(CACHE).then((c) => c.addAll(SHELL)).then(() => self.skipWaiting()));
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

// The server first (the page always matches it), the copy kept when it
// can't be reached.
self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== "GET" || url.origin !== location.origin || LIVE.some((p) => url.pathname.startsWith(p))) return;
  const key = url.pathname === "/index.html" || e.request.mode === "navigate" ? "/" : url.pathname;
  e.respondWith(
    fetch(e.request)
      .then((r) => {
        if (r.ok && SHELL.includes(key)) {
          const copy = r.clone();
          caches.open(CACHE).then((c) => c.put(key, copy));
        }
        return r;
      })
      .catch(() => caches.match(key).then((r) => r || Response.error())),
  );
});

self.addEventListener("push", (e) => {
  let m = {};
  try {
    m = e.data ? e.data.json() : {};
  } catch (err) {
    m = { title: "Tern", body: e.data ? e.data.text() : "" };
  }
  e.waitUntil(
    self.registration.showNotification(m.title || "Tern", {
      body: m.body || "",
      tag: m.tag || "tern",
      renotify: true,
      icon: "/icon-192.png",
      badge: "/icon-192.png",
      data: { url: m.url || "/" },
    }),
  );
});

// A tap opens its agent: in the page already open, else in a new one.
self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const url = new URL(e.notification.data?.url || "/", location.origin).href;
  e.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((list) => {
      const page = list.find((c) => new URL(c.url).origin === location.origin);
      if (page) {
        page.postMessage({ t: "open", url });
        return page.focus();
      }
      return self.clients.openWindow(url);
    }),
  );
});

// The browser dropped the subscription (its keys changed): subscribe again
// and tell the server, as the page does.
self.addEventListener("pushsubscriptionchange", (e) => {
  e.waitUntil(
    fetch("/push/key")
      .then((r) => r.json())
      .then(({ key }) => self.registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: bytes(key) }))
      .then((sub) => fetch("/push/subscribe", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(sub) }))
      .catch(() => {}),
  );
});

// A base64url key as bytes, as every browser takes it.
function bytes(b64) {
  const s = atob(b64.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (b64.length % 4)) % 4));
  return Uint8Array.from(s, (c) => c.charCodeAt(0));
}
