// Fork-local: the route of the Key Quota page (key-quota-usage.tsx).
//
// Like the page's copy, the label stays out of the Lingui catalogs, so syncing
// with upstream does not conflict in them. It is a plain descriptor rather than
// a macro, and its Chinese text is added to the loaded catalog here.
import { i18n } from "../i18n";

i18n.load("zh", { "fork.key-quota": "Key 额度" });

export const keyQuotaRoute = {
  id: "key-quota",
  path: "/key-quota",
  label: { id: "fork.key-quota", message: "Key Quota" },
} as const;
