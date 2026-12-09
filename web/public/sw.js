// Keeps the app usable without a connection after the first visit: the page,
// its scripts and the engine are stored and served from the store. Map
// background tiles come from other sites and are not stored; without a
// connection the map shows results on a plain background.
//
// Some static hosts cannot send the two headers that make a page
// "cross-origin isolated". The app does not need them. Setting
// ISOLATE to true adds them here for hosts where finer memory readings
// are wanted; see docs/guides/browser-app.md.
const VERSION = "netweevil-web-1";
const ISOLATE = false;

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(VERSION)
      .then((cache) => cache.addAll(["./", "./favicon.svg", "./manifest.webmanifest"]))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((key) => key !== VERSION).map((key) => caches.delete(key))))
      .then(() => self.clients.claim()),
  );
});

function isolated(response) {
  if (!ISOLATE || !response || response.status === 0) return response;
  const headers = new Headers(response.headers);
  headers.set("Cross-Origin-Opener-Policy", "same-origin");
  headers.set("Cross-Origin-Embedder-Policy", "credentialless");
  return new Response(response.body, { status: response.status, statusText: response.statusText, headers });
}

async function fromNetwork(request, cache) {
  const response = await fetch(request);
  if (response.ok && response.type === "basic") await cache.put(request, response.clone());
  return response;
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  event.respondWith(
    (async () => {
      const cache = await caches.open(VERSION);
      const cached = await cache.match(request, { ignoreSearch: request.mode === "navigate" });
      // File names under assets/ carry a hash of their content: a stored copy is always current.
      if (cached && url.pathname.includes("/assets/")) return isolated(cached);
      try {
        return isolated(await fromNetwork(request, cache));
      } catch (error) {
        if (cached) return isolated(cached);
        if (request.mode === "navigate") {
          const shell = await cache.match("./");
          if (shell) return isolated(shell);
        }
        throw error;
      }
    })(),
  );
});
