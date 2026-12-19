// Fork-local: the icons and page elements of the fork's own pages, which
// App.tsx spreads into its tables. The routes are in key-quota-route.ts; both
// tables are typed by route id, so a page missing here fails to compile.
import type { ComponentType, ReactNode } from "react";
import { CoinsIcon, GaugeIcon } from "lucide-react";

import type { ForkRouteId } from "./key-quota-route";
import { KeyQuotaPage, type AccountOption } from "./key-quota-usage";
import { KeyTokenPage } from "./key-token-usage";

export const forkIcons: Record<ForkRouteId, ComponentType<{ className?: string }>> = {
  "key-quota": GaugeIcon,
  "key-tokens": CoinsIcon,
};

export function forkPages({
  accounts,
}: {
  accounts: readonly AccountOption[];
}): Record<ForkRouteId, ReactNode> {
  return {
    "key-quota": <KeyQuotaPage accounts={accounts} />,
    "key-tokens": <KeyTokenPage accounts={accounts} />,
  };
}
