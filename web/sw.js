// Notifications outlive this page's rendering context, and only a worker keeps
// the click handler working when the tab is backgrounded (Android browsers
// route taps through it). The worker deliberately has no fetch handler: Rope
// embeds its own assets in the executable, so caching here could only trap a
// browser on a stale build.
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", event => event.waitUntil(self.clients.claim()));

self.addEventListener("notificationclick", event => {
  event.notification.close();
  const session = event.notification.data?.session || null;
  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then(clients => {
      for (const client of clients) {
        // Bring the conversation the notification came from into view.
        client.postMessage({ type: "open", session });
        return client.focus();
      }
      return self.clients.openWindow("/");
    })
  );
});
