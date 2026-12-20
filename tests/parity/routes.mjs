// The parity route list: every top-level area of the desktop web UI (its sidebar
// sections, header menus and app routes under renderer/app) and one representative
// URL per dynamic template. IDs are real public records on 6529.io.
//
// web: true   -> the same path exists on 6529.io and is compared
// web: false  -> desktop-only (6529 Desktop pages, or pages the website does not have)
// template    -> the app/ route template the URL exercises (dynamic ones only)
// forkOnly    -> a page only the 6529-core fork bundle has (its local
//                features). With the website bundle (--layout website) it must
//                answer 404. The browser connector is in both bundles (website
//                PR #4904), so it is desktop-only but not fork-only.

export const MEMES_MAIN_STAGE = "b6128077-ea78-4dd9-b381-52c4eadb2077"; // RANK wave
export const MEMES_CHAT = "0849642f-1770-4de2-9cbc-70aae59c17ff"; // CHAT wave
export const PROFILE = "punk6529";

export const ROUTES = [
  // Home and waves (Brain)
  { path: "/", area: "home", web: true },
  { path: "/waves", area: "waves", web: true },
  { path: `/waves/${MEMES_MAIN_STAGE}`, area: "waves", template: "/waves/[wave]", web: true, note: "rank wave" },
  { path: `/waves/${MEMES_CHAT}`, area: "waves", template: "/waves/[wave]", web: true, note: "chat wave" },
  { path: `/waves/${MEMES_MAIN_STAGE}/decisions`, area: "waves", template: "/waves/[wave]/decisions", web: true },
  { path: "/waves/create", area: "waves", web: true },
  { path: "/discover", area: "waves", web: true },
  { path: "/messages", area: "messages", web: true },
  { path: "/notifications", area: "notifications", web: true },
  { path: "/bookmarks", area: "waves", web: true },

  // Profiles
  { path: `/${PROFILE}`, area: "profile", template: "/[user]/(profile)", web: true },
  { path: `/${PROFILE}/collected`, area: "profile", template: "/[user]/(profile)/collected", web: true },
  { path: `/${PROFILE}/identity`, area: "profile", template: "/[user]/identity", web: true },
  { path: `/${PROFILE}/brain`, area: "profile", template: "/[user]/(profile)/brain", web: true },
  { path: `/${PROFILE}/waves`, area: "profile", template: "/[user]/waves", web: true },
  { path: `/${PROFILE}/followers`, area: "profile", template: "/[user]/followers", web: true },

  // NFTs
  { path: "/the-memes", area: "nfts", web: true },
  { path: "/the-memes/1", area: "nfts", template: "/the-memes/[id]", web: true },
  { path: "/the-memes/1/distribution", area: "nfts", template: "/the-memes/[id]/distribution", web: true },
  { path: "/6529-gradient", area: "nfts", web: true },
  { path: "/6529-gradient/1", area: "nfts", template: "/6529-gradient/[id]", web: true },
  { path: "/nextgen", area: "nfts", template: "/nextgen/[[...view]]", web: true },
  { path: "/nextgen/token/10000000000", area: "nfts", template: "/nextgen/token/[token]/[[...view]]", web: true },
  { path: "/meme-lab", area: "nfts", web: true },
  { path: "/meme-lab/1", area: "nfts", template: "/meme-lab/[id]", web: true },
  { path: "/rememes", area: "nfts", web: true },
  { path: "/nft-activity", area: "nfts", web: true },
  { path: "/meme-calendar", area: "nfts", web: true },
  { path: "/collect", area: "nfts", web: true },

  // Museum
  { path: "/museum/network", area: "museum", web: true },
  { path: "/museum/genesis/fidenza", area: "museum", web: true },

  // Network
  { path: "/network", area: "network", web: true },
  { path: "/network/activity", area: "network", web: true },
  { path: "/network/levels", area: "network", web: true },
  { path: "/network/tdh", area: "network", web: true },
  { path: "/network/health", area: "network", web: true },
  { path: "/xtdh", area: "network", web: true },
  { path: "/rep/categories", area: "network", web: true },

  // About
  { path: "/about", area: "about", web: true },
  { path: "/about/the-memes", area: "about", template: "/about/[section]", web: true },
  { path: "/about/tech/wallet-authentication", area: "about", web: true },
  { path: "/about/release-notes", area: "about", web: true, note: "route handler" },

  // Tools and data
  { path: "/tools", area: "tools", web: true },
  { path: "/tools/api", area: "tools", web: true },
  { path: "/tools/block-finder", area: "tools", web: true },
  { path: "/tools/time-zones", area: "tools", web: true },
  { path: "/tools/app-wallets", area: "tools", web: true },
  { path: "/tools/subscriptions-report", area: "tools", web: true },
  { path: "/delegation/delegation-center", area: "tools", template: "/delegation/[...section]", web: true },
  { path: "/open-data", area: "tools", web: true },

  // Settings and preferences
  { path: "/preferences", area: "settings", web: true },
  { path: "/content-preferences", area: "settings", web: true },

  // Other areas
  { path: "/drop-forge", area: "other", web: true },
  { path: "/safe-collecting", area: "other", web: true },
  { path: "/validator", area: "other", web: true },

  // Desktop-only
  { path: "/core/core-info", area: "desktop", web: false, forkOnly: true },
  { path: "/core/core-wallets", area: "desktop", web: false, forkOnly: true },
  { path: "/core/core-wallets/import-wallet", area: "desktop", web: false, forkOnly: true },
  { path: "/core/eth-transactions", area: "desktop", web: false, forkOnly: true },
  { path: "/core/tdh-calculation", area: "desktop", web: false, forkOnly: true },
  { path: "/browser-connector", area: "desktop", web: false, note: "opened in the system browser by the connect flow" },
  { path: "/accept-connection-sharing", area: "desktop", web: true },

  // Not found
  { path: "/parity-route-that-does-not-exist", area: "error", web: true, expectStatus: 404 },
];

/** Web bundle layouts the suite knows (see web/README.md). */
export const LAYOUTS = ["fork", "website"];

/**
 * The route list for a bundle layout. With the website bundle the fork-only
 * pages are still visited, but must be absent (404) and nothing more.
 */
export function routesFor(layout = "fork") {
  if (!LAYOUTS.includes(layout)) throw new Error(`unknown layout ${layout}; use ${LAYOUTS.join(" or ")}`);
  if (layout === "fork") return ROUTES;
  return ROUTES.map((r) => (r.forkOnly ? { ...r, expectStatus: 404, absent: true } : r));
}
