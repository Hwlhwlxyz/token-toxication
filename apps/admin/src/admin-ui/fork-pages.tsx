// Fork-local: the icons and page elements of the fork's own pages, which
// App.tsx spreads into its tables, and their sidebar entries. The routes are in
// key-quota-route.ts; both tables are typed by route id, so a page missing here
// fails to compile.
import type { ComponentType, ReactNode } from "react";
import { CoinsIcon, GaugeIcon } from "lucide-react";
import { NavLink, useLocation } from "react-router";

import { buttonVariants } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { adminPathId, adminRouteLabel, adminRoutePath } from "../admin-routes";
import { forkNavigation, type ForkRouteId } from "./key-quota-route";
import { KeyQuotaPage, type AccountOption } from "./key-quota-usage";
import { KeyTokenPage } from "./key-token-usage";

export const forkIcons: Record<ForkRouteId, ComponentType<{ className?: string }>> = {
  "key-quota": GaugeIcon,
  "key-tokens": CoinsIcon,
};

/**
 * The fork's sidebar entries: App.tsx renders this at the end of its own
 * navigation, so they sit below all of upstream's, after a separator. Each
 * entry is drawn the way App.tsx draws upstream's.
 */
export function ForkNavigation() {
  const location = useLocation();
  const current = adminPathId(location.pathname);
  return (
    <>
      <Separator className="my-2 bg-sidebar-border" />
      {forkNavigation.map((item) => {
        const Icon = forkIcons[item.id];
        return (
          <NavLink
            key={item.id}
            to={adminRoutePath(item.id)}
            className={buttonVariants({
              variant: item.activeIds.some((id) => id === current) ? "secondary" : "ghost",
              className: "justify-start",
            })}
          >
            <Icon data-icon="inline-start" />
            {adminRouteLabel(item.id)}
          </NavLink>
        );
      })}
    </>
  );
}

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
