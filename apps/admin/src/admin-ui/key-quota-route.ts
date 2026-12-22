// Fork-local: the routes of the fork's own pages, and their sidebar entries.
//
// admin-routes.tsx spreads these lists into its own, so a new fork page is added
// here and in fork-pages.tsx without touching another upstream file.
//
// Like the pages' copy, the labels stay out of the Lingui catalogs, so syncing
// with upstream does not conflict in them. They are plain descriptors rather
// than macros, and their Chinese text is added to the loaded catalog here.
import { i18n } from "../i18n";

i18n.load("zh", { "fork.key-quota": "Key 额度", "fork.key-tokens": "Token 用量" });

export const forkRoutes = [
  {
    id: "key-quota",
    path: "/key-quota",
    label: { id: "fork.key-quota", message: "Key Quota" },
  },
  {
    id: "key-tokens",
    path: "/key-tokens",
    label: { id: "fork.key-tokens", message: "Token Usage" },
  },
] as const;

export type ForkRouteId = (typeof forkRoutes)[number]["id"];

/** Sidebar entries, below all of upstream's behind a separator; see ForkNavigation. */
export const forkNavigation = [
  { id: "key-quota", activeIds: ["key-quota"] },
  { id: "key-tokens", activeIds: ["key-tokens"] },
] as const satisfies ReadonlyArray<{ id: ForkRouteId; activeIds: readonly ForkRouteId[] }>;
