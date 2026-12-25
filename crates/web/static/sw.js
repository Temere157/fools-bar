// Keeps the page and its bundle so the UI opens without a connection, showing the documents it stored on earlier visits.
// The files aren't versioned by name, so the network is always tried first, keeping the UI current whenever the server can be reached, and the copy from the last visit is used only when it can't.
// The sync WebSocket never passes through here; only the page's own files do.
const CACHE = "fools-bar";

// Relative to this script, which is served beside the page, so they work under any path a proxy serves the UI from.
const SHELL = [
  "./",
  "index.html",
  "style.css",
  "fools-bar-web.js",
  "fools-bar-web_bg.wasm",
  "logo.svg",
  "logo-small.svg",
  "manifest.webmanifest",
];

self.addEventListener("install", (event) => {
  // A failure here, such as the proxy asking to sign in again, leaves the previous worker in charge.
  event.waitUntil(
    caches.open(CACHE).then((cache) => cache.addAll(SHELL)).then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET" || new URL(request.url).origin !== self.location.origin) {
    return;
  }
  const cached = () => caches.match(request, { ignoreSearch: true });
  event.respondWith(
    fetch(request)
      .then(async (response) => {
        // A redirect is likely the proxy's sign-in page, which mustn't stand in for the UI later.
        if (response.ok && !response.redirected) {
          const copy = response.clone();
          caches.open(CACHE).then((cache) => cache.put(request, copy));
        }
        // A proxy whose server is down answers with an error of its own, which the copy is more use than; its other answers, such as asking to sign in, still go through.
        if (response.status >= 500) {
          return (await cached()) || response;
        }
        return response;
      })
      .catch(() => cached().then((copy) => copy || Promise.reject(new Error("offline")))),
  );
});
