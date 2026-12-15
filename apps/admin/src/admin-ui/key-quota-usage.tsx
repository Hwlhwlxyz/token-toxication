// Fork-local view: how much of a Codex account's weekly quota each API key used.
//
// Self-contained on purpose, so syncing with upstream rarely conflicts: it calls
// its endpoint with fetch instead of the generated SDK, and keeps its English
// and Chinese copy here instead of in the Lingui catalogs.
import { useEffect, useState } from "react";
import { useLingui } from "@lingui/react";

import { getStoredToken } from "../api";
import { formatDate } from "./helpers";
import { Progress } from "@/components/ui/progress";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

type KeyUsage = {
  apiKeyId: string;
  name: string | null;
  points: number;
  provisionalPoints: number;
  requests: number;
};

type CycleUsage = {
  cycleResetAt: string;
  observedAt: string;
  usedPercent: number;
  keys: KeyUsage[];
  externalPoints: number;
  pendingPoints: number;
  unpricedModels?: string[];
};

type KeyUsageResponse = {
  runningRequests: number;
  cycle: CycleUsage | null;
};

const copy = {
  en: {
    title: "Weekly quota by API key",
    summary: (used: string, reset: string, observed: string) =>
      `Account used ${used} this cycle · resets ${reset} · sampled ${observed}`,
    key: "API key",
    requests: "Requests",
    share: "Weekly quota used",
    deleted: (id: string) => `Deleted key ${id}`,
    external: "Outside this relay",
    pending: "Not attributed yet",
    provisional: "includes a provisional estimate",
    running: (count: number) =>
      `${count} request(s) running on this account; the latest figures are provisional.`,
    note: "Each rise of the account's weekly percentage goes to the key in use at the time. When several keys were in use, it is split by the estimated cost of their requests (tokens at each model's list price). Upstream reports whole percentages, so expect about one point of error. Direct use of the account that overlaps a key's use is counted against that key.",
    unpriced: (models: string) =>
      `No price configured for: ${models}. Their requests are weighed at the fallback rates.`,
    empty: "No weekly quota samples for this account yet.",
    failed: "Could not load key usage",
  },
  zh: {
    title: "各 API Key 的周额度用量",
    summary: (used: string, reset: string, observed: string) =>
      `账号本周期已用 ${used} · ${reset} 重置 · 取样于 ${observed}`,
    key: "API Key",
    requests: "请求数",
    share: "占周额度",
    deleted: (id: string) => `已删除的 Key ${id}`,
    external: "本服务之外的用量",
    pending: "暂未归属",
    provisional: "含暂估",
    running: (count: number) => `该账号有 ${count} 个请求正在进行，最新数字为暂估。`,
    note: "估算方法：账号周额度百分比每次上涨，归给当时在用的 Key；多个 Key 同时在用时，按各自请求的估算消耗（token 数 × 模型单价）拆分。上游只给整数百分比，误差约 1 个百分点。在本服务之外直接使用账号，如果与某个 Key 的使用时间重叠，会被算到那个 Key 上。",
    unpriced: (models: string) => `以下模型没有配置单价，按默认单价估算：${models}`,
    empty: "该账号还没有周额度取样数据。",
    failed: "无法加载 Key 用量",
  },
};

type Copy = typeof copy.en;

function percent(points: number) {
  return `${points.toFixed(1)}%`;
}

type Row = {
  id: string;
  label: string;
  requests: string;
  points: number;
  provisional: boolean;
  muted: boolean;
};

function usageRows(cycle: CycleUsage, text: Copy): Row[] {
  const rows: Row[] = cycle.keys.map((key) => ({
    id: key.apiKeyId,
    label: key.name ?? text.deleted(key.apiKeyId.slice(0, 8)),
    requests: String(key.requests),
    points: key.points,
    provisional: key.provisionalPoints > 0,
    muted: false,
  }));
  // Usage the relay cannot pin on one of its keys: listed only when there is some.
  const unattributed = (label: string, points: number): Row => ({
    id: label,
    label,
    requests: "—",
    points,
    provisional: false,
    muted: true,
  });
  if (cycle.externalPoints > 0) rows.push(unattributed(text.external, cycle.externalPoints));
  if (cycle.pendingPoints > 0) rows.push(unattributed(text.pending, cycle.pendingPoints));
  return rows;
}

export type KeyUsageResult = { usage: KeyUsageResponse } | { error: string };

/** Fetches the per-key usage, or returns null without fetching until the account has a fresh sample. */
export function loadKeyUsage(
  accountId: string | undefined,
  sampledAfter: unknown,
): Promise<KeyUsageResult> | null {
  if (!accountId || !sampledAfter) {
    return null;
  }
  return fetch(`/admin/api/provider-accounts/${encodeURIComponent(accountId)}/codex/key-usage`, {
    headers: { Authorization: `Bearer ${getStoredToken() ?? ""}` },
  })
    .then(async (response) => {
      if (!response.ok) {
        throw new Error(`${response.status} ${response.statusText}`);
      }
      return { usage: (await response.json()) as KeyUsageResponse };
    })
    .catch((cause: unknown) => ({
      error: cause instanceof Error ? cause.message : String(cause),
    }));
}

export function KeyQuotaUsage({
  accountId,
  sampledAfter,
}: {
  accountId: string | undefined;
  /** Load once this is set: opening the quota dialog takes a fresh sample first. */
  sampledAfter: unknown;
}) {
  // Remember which request a result belongs to, so a stale one is never shown.
  const [loaded, setLoaded] = useState<{
    accountId: string | undefined;
    sampledAfter: unknown;
    result: KeyUsageResult;
  } | null>(null);

  useEffect(() => {
    const request = loadKeyUsage(accountId, sampledAfter);
    if (!request) {
      return;
    }
    let cancelled = false;
    void request.then((result) => {
      if (!cancelled) setLoaded({ accountId, sampledAfter, result });
    });
    return () => {
      cancelled = true;
    };
  }, [accountId, sampledAfter]);

  const current =
    loaded && loaded.accountId === accountId && loaded.sampledAfter === sampledAfter
      ? loaded.result
      : null;
  return current ? <KeyQuotaUsageView result={current} /> : null;
}

export function KeyQuotaUsageView({ result }: { result: KeyUsageResult }) {
  const { i18n } = useLingui();
  const text: Copy = i18n.locale === "zh" ? copy.zh : copy.en;

  if ("error" in result) {
    return (
      <p className="text-xs text-muted-foreground">
        {text.failed}: {result.error}
      </p>
    );
  }
  const usage = result.usage;
  const cycle = usage.cycle;
  const rows = cycle ? usageRows(cycle, text) : [];

  return (
    <section className="min-w-0 rounded-lg border p-4">
      <h4 className="text-sm font-medium">{text.title}</h4>
      {cycle ? (
        <>
          <p className="mt-1 text-xs text-muted-foreground">
            {text.summary(
              percent(cycle.usedPercent),
              formatDate(cycle.cycleResetAt),
              formatDate(cycle.observedAt),
            )}
          </p>
          <div className="mt-3 w-full min-w-0 max-w-full overflow-x-auto rounded-md border">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{text.key}</TableHead>
                  <TableHead className="text-right">{text.requests}</TableHead>
                  <TableHead>{text.share}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((row) => (
                  <TableRow key={row.id} className={row.muted ? "text-muted-foreground" : ""}>
                    <TableCell className="max-w-48 truncate">{row.label}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">
                      {row.requests}
                    </TableCell>
                    <TableCell>
                      <div className="flex items-center gap-3">
                        <Progress value={Math.min(row.points, 100)} className="min-w-24" />
                        <span
                          className="w-16 text-right font-mono text-xs tabular-nums"
                          title={row.provisional ? text.provisional : undefined}
                        >
                          {row.provisional ? "≈ " : ""}
                          {percent(row.points)}
                        </span>
                      </div>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
          {usage.runningRequests > 0 ? (
            <p className="mt-3 text-xs text-muted-foreground">
              {text.running(usage.runningRequests)}
            </p>
          ) : null}
          <p className="mt-3 text-xs text-muted-foreground">{text.note}</p>
          {cycle.unpricedModels?.length ? (
            <p className="mt-2 text-xs text-muted-foreground">
              {text.unpriced(cycle.unpricedModels.join(", "))}
            </p>
          ) : null}
        </>
      ) : (
        <p className="mt-1 text-xs text-muted-foreground">{text.empty}</p>
      )}
    </section>
  );
}
