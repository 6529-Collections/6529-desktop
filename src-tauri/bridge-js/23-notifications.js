// OWNER: bridge-misc. window.notifications (showNotification, setBadge) and
// window.api.on/offNotificationNavigate. Native notifications and badge:
// src/bridge/notifications.rs. A click emits `notification-navigate` with
// { path, targetAddress, targetProfileId, targetProfileHandle }.

const optionalString = function (value) {
  return typeof value === "string" ? value : null;
};

const warnNotification = function (e) {
  console.warn("[6529 Desktop] notification failed:", e);
};

window.notifications = {
  // (id, pfp, title, body, redirectPath, navigationContext). The picture is
  // a remote URL and is not shown by native notifications.
  showNotification: function (id, _pfp, title, body, redirectPath, navigationContext) {
    const ctx =
      navigationContext && typeof navigationContext === "object"
        ? {
            targetAddress: optionalString(navigationContext.targetAddress),
            targetProfileId: optionalString(navigationContext.targetProfileId),
            targetProfileHandle: optionalString(navigationContext.targetProfileHandle),
          }
        : null;
    invoke("notifications_show", {
      id: typeof id === "number" || typeof id === "string" ? id : String(id),
      title: optionalString(title),
      body: optionalString(body),
      redirectPath: optionalString(redirectPath),
      navigationContext: ctx,
    }).catch(warnNotification);
  },
  setBadge: function (count) {
    const n = Math.floor(Number(count));
    const safe = Number.isFinite(n) ? Math.min(Math.max(n, 0), 1000000) : 0;
    invoke("notifications_set_badge", { count: safe }).catch(warnNotification);
  },
};

const notificationNavigate = hostChannel("notification-navigate");
window.api.onNotificationNavigate = function (cb) {
  notificationNavigate.on(cb);
};
window.api.offNotificationNavigate = function (cb) {
  notificationNavigate.off(cb);
};
