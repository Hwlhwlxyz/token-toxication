// Fork-local page: how much of a Codex account's weekly quota each API key
// used, in the current cycle and in the past cycles the server has stored.
//
// Self-contained on purpose, so syncing with upstream rarely conflicts: it calls
// its endpoints with fetch instead of the generated SDK, and keeps its English
// and Chinese copy here instead of in the Lingui catalogs.
import { useEffect, useState } from "react";
import { useLingui } from "@lingui/react";
import { RefreshCwIcon } from "lucide-react";
import { useSearchParams } from "react-router";

import { getStoredToken } from "../api";
import { formatDate, isCodexSubscriptionAuth } from "./helpers";
import { KeyCapsView, loadKeyCaps, type KeyCapsResult } from "./key-account-caps";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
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
  /** Used before the cycle began (quota came back part-way through a window); no key's share. */
  startPercent: number;
  keys: KeyUsage[];
  externalPoints: number;
  pendingPoints: number;
  unpricedModels?: string[];
};

type KeyUsageResponse = {
  runningRequests: number;
  cycle: CycleUsage | null;
};

export type TokenCounts = {
  points: number;
  requests: number;
  uncachedInputTokens: number;
  cachedInputTokens: number;
  outputTokens: number;
};

export type StoredModelUsage = TokenCounts & {
  model: string;
  /** "" when the requests had no service tier. */
  serviceTier: string;
};

export type StoredKeyUsage = TokenCounts & {
  apiKeyId: string;
  name: string | null;
  models: StoredModelUsage[];
};

export type StoredCycle = {
  /** Unique id of the cycle. */
  firstSampleAt: string;
  /** false while the cycle is still in progress. */
  closed: boolean;
  cycleStartedAt: string;
  /** Scheduled reset; cycles often end earlier. */
  cycleResetAt: string;
  /** Last sample of the cycle. */
  observedAt: string;
  usedPercent: number;
  /** Used before the cycle began (quota came back part-way through a window); no key's share. */
  startPercent: number;
  externalPoints: number;
  pendingPoints: number;
  keys: StoredKeyUsage[];
  /** Use by model from the spans where only that model ran; see key-token-usage.tsx. */
  modelRates?: StoredModelRate[];
};

export type StoredModelRate = {
  model: string;
  /** "" when the requests had no service tier. */
  serviceTier: string;
  /** Settled spans where only this model and tier ran, with or without a rise. */
  spans: number;
  /** How far the weekly percentage rose over those spans. */
  points: number;
  requests: number;
  uncachedInputTokens: number;
  cachedInputTokens: number;
  outputTokens: number;
  /** Estimated cost at the weights file's prices: credits with the built-in file. */
  cost: number;
};

export type KeyUsageCyclesResponse = {
  accountId: string;
  /** null until the server's recorder has run since it started. */
  recordedAt: string | null;
  /** Newest first. */
  cycles: StoredCycle[];
};

const copy = {
  en: {
    pageTitle: "Key quota",
    pageBody:
      "How much of a Codex account's weekly quota each API key used, estimated from the quota samples and the request log.",
    account: "Account",
    refresh: "Refresh",
    loading: "Loading…",
    noAccounts:
      "No Codex subscription account yet. Quota use by key is tracked for Codex subscription accounts only.",
    title: "Current cycle",
    summary: (used: string, reset: string, observed: string) =>
      `Account used ${used} this cycle · resets ${reset} · sampled ${observed}`,
    key: "API key",
    requests: "Requests",
    share: "Weekly quota used",
    deleted: (id: string) => `Deleted key ${id}`,
    external: "Outside this relay",
    before: "Used before this cycle began",
    pending: "Not attributed yet",
    provisional: "includes a provisional estimate",
    running: (count: number) =>
      `${count} request(s) running on this account; the latest figures are provisional.`,
    note: "Each rise of the account's weekly percentage goes to the key in use at the time. When several keys were in use, it is split by the estimated cost of their requests (tokens at each model's list price). Upstream reports whole percentages, so expect about one point of error. Direct use of the account that overlaps a key's use is counted against that key.",
    unpriced: (models: string) =>
      `No price configured for: ${models}. Their requests are weighed at the fallback rates.`,
    empty: "No weekly quota samples for this account yet.",
    failed: "Could not load key usage",
    pastTitle: "Past cycles",
    inProgress: "in progress",
    model: "Model",
    uncachedInput: "Uncached input",
    cachedInput: "Cached input",
    output: "Output",
    notRecorded:
      "The usage recorder has not run since the server started, so this history may be out of date.",
    noCycles: "No cycles recorded yet.",
    cyclesFailed: "Could not load past cycles",
  },
  zh: {
    pageTitle: "Key 额度",
    pageBody: "每个 Codex 账号的周额度被各 API Key 用了多少，根据额度取样和请求日志估算。",
    account: "账号",
    refresh: "刷新",
    loading: "加载中…",
    noAccounts: "还没有 Codex 订阅账号。按 Key 统计额度用量只支持 Codex 订阅账号。",
    title: "当前周期",
    summary: (used: string, reset: string, observed: string) =>
      `账号本周期已用 ${used} · ${reset} 重置 · 取样于 ${observed}`,
    key: "API Key",
    requests: "请求数",
    share: "占周额度",
    deleted: (id: string) => `已删除的 Key ${id}`,
    external: "本服务之外的用量",
    before: "本周期开始前已用",
    pending: "暂未归属",
    provisional: "含暂估",
    running: (count: number) => `该账号有 ${count} 个请求正在进行，最新数字为暂估。`,
    note: "估算方法：账号周额度百分比每次上涨，归给当时在用的 Key；多个 Key 同时在用时，按各自请求的估算消耗（token 数 × 模型单价）拆分。上游只给整数百分比，误差约 1 个百分点。在本服务之外直接使用账号，如果与某个 Key 的使用时间重叠，会被算到那个 Key 上。",
    unpriced: (models: string) => `以下模型没有配置单价，按默认单价估算：${models}`,
    empty: "该账号还没有周额度取样数据。",
    failed: "无法加载 Key 用量",
    pastTitle: "历史周期",
    inProgress: "进行中",
    model: "模型",
    uncachedInput: "未缓存输入",
    cachedInput: "缓存输入",
    output: "输出",
    notRecorded: "服务启动后用量记录任务还没有运行过，下面的历史可能不是最新的。",
    noCycles: "还没有记录到周期。",
    cyclesFailed: "无法加载历史周期",
  },
};

type Copy = typeof copy.en;

function percent(points: number) {
  return `${points.toFixed(1)}%`;
}

function tokens(count: number) {
  return count.toLocaleString("en-US");
}

function keyLabel(key: { apiKeyId: string; name: string | null }, text: Copy) {
  return key.name ?? text.deleted(key.apiKeyId.slice(0, 8));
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
    label: keyLabel(key, text),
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
  if (cycle.startPercent > 0) rows.push(unattributed(text.before, cycle.startPercent));
  return rows;
}

export type KeyUsageResult = { usage: KeyUsageResponse } | { error: string };
export type KeyUsageCyclesResult = { cycles: KeyUsageCyclesResponse } | { error: string };

/** GETs JSON from one of the account's key-usage endpoints; resolves to { error } instead of rejecting. */
function fetchKeyUsage<T>(
  accountId: string,
  path: string,
): Promise<{ data: T } | { error: string }> {
  const url = `/admin/api/provider-accounts/${encodeURIComponent(accountId)}/codex/key-usage${path}`;
  return fetch(url, { headers: { Authorization: `Bearer ${getStoredToken() ?? ""}` } })
    .then(async (response) => {
      if (!response.ok) {
        throw new Error(`${response.status} ${response.statusText}`);
      }
      return { data: (await response.json()) as T };
    })
    .catch((cause: unknown) => ({
      error: cause instanceof Error ? cause.message : String(cause),
    }));
}

/** Fetches the current cycle's per-key usage, or returns null without fetching when no account is chosen. */
export function loadKeyUsage(accountId: string | undefined): Promise<KeyUsageResult> | null {
  if (!accountId) {
    return null;
  }
  return fetchKeyUsage<KeyUsageResponse>(accountId, "").then((result) =>
    "error" in result ? result : { usage: result.data },
  );
}

/** Fetches the stored cycles, or returns null without fetching when no account is chosen. */
export function loadKeyUsageCycles(
  accountId: string | undefined,
): Promise<KeyUsageCyclesResult> | null {
  if (!accountId) {
    return null;
  }
  return fetchKeyUsage<KeyUsageCyclesResponse>(accountId, "/cycles").then((result) =>
    "error" in result ? result : { cycles: result.data },
  );
}

export type AccountOption = { id: string; name: string; authMode: string };

/** The Codex subscription accounts, and the one `?account=` names or else the first. */
export function useCodexAccount(accounts: readonly AccountOption[]) {
  const [searchParams, setSearchParams] = useSearchParams();
  const options = accounts.filter((account) => isCodexSubscriptionAuth(account.authMode));
  const requested = searchParams.get("account");
  const account = options.find((option) => option.id === requested) ?? options[0];
  return { options, account, choose: (id: string) => setSearchParams({ account: id }) };
}

/** A chooser among several accounts, or the only account's name. */
export function CodexAccountSelect({
  options,
  account,
  label,
  onChoose,
}: {
  options: readonly AccountOption[];
  account: AccountOption;
  label: string;
  onChoose: (id: string) => void;
}) {
  if (options.length <= 1) {
    return <span className="max-w-64 truncate text-sm text-muted-foreground">{account.name}</span>;
  }
  return (
    <Select value={account.id} onValueChange={onChoose}>
      <SelectTrigger aria-label={label}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectGroup>
          {options.map((option) => (
            <SelectItem key={option.id} value={option.id}>
              {option.name}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  );
}

/** The page: one Codex subscription account at a time, chosen with `?account=`. */
export function KeyQuotaPage({ accounts }: { accounts: readonly AccountOption[] }) {
  const { i18n } = useLingui();
  const text: Copy = i18n.locale === "zh" ? copy.zh : copy.en;
  const [refreshes, setRefreshes] = useState(0);
  const { options, account, choose } = useCodexAccount(accounts);
  const accountId = account?.id;

  // Remember which account a result belongs to, so another account's is never shown.
  // The two results are kept apart: the current cycle shows before the history has loaded.
  const [loaded, setLoaded] = useState<{
    accountId: string;
    refreshes: number;
    result: KeyUsageResult;
  } | null>(null);
  const [loadedCycles, setLoadedCycles] = useState<{
    accountId: string;
    result: KeyUsageCyclesResult;
  } | null>(null);
  const [loadedCaps, setLoadedCaps] = useState<{
    accountId: string;
    result: KeyCapsResult;
  } | null>(null);

  useEffect(() => {
    const request = loadKeyUsage(accountId);
    if (!request || !accountId) {
      return;
    }
    let cancelled = false;
    void request.then((result) => {
      if (cancelled) return;
      setLoaded({ accountId, refreshes, result });
      // The server answers these reads one at a time and gives up on one that
      // waits a second, so the history and then the caps are asked for after
      // the current cycle.
      void loadKeyUsageCycles(accountId)?.then((cycles) => {
        if (cancelled) return;
        setLoadedCycles({ accountId, result: cycles });
        void loadKeyCaps(accountId)?.then((caps) => {
          if (!cancelled) setLoadedCaps({ accountId, result: caps });
        });
      });
    });
    return () => {
      cancelled = true;
    };
  }, [accountId, refreshes]);

  const current = loaded && loaded.accountId === accountId ? loaded : null;
  const currentCycles =
    loadedCycles && loadedCycles.accountId === accountId ? loadedCycles.result : null;
  const currentCaps = loadedCaps && loadedCaps.accountId === accountId ? loadedCaps.result : null;

  return (
    <section className="flex min-w-0 flex-col gap-5" aria-label={text.pageTitle}>
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h2 className="text-lg font-semibold">{text.pageTitle}</h2>
          <p className="text-sm text-muted-foreground">{text.pageBody}</p>
        </div>
        {account ? (
          <div className="flex items-center gap-2">
            <CodexAccountSelect
              options={options}
              account={account}
              label={text.account}
              onChoose={choose}
            />
            <Button
              variant="outline"
              onClick={() => setRefreshes((count) => count + 1)}
              disabled={current?.refreshes !== refreshes}
            >
              <RefreshCwIcon data-icon="inline-start" />
              {text.refresh}
            </Button>
          </div>
        ) : null}
      </div>
      {!account ? (
        <p className="rounded-md border border-dashed p-6 text-center text-sm text-muted-foreground">
          {text.noAccounts}
        </p>
      ) : current ? (
        <>
          <KeyQuotaUsageView result={current.result} />
          {currentCaps ? (
            <KeyCapsView
              result={currentCaps}
              onSaved={(caps) => setLoadedCaps({ accountId: caps.accountId, result: { caps } })}
            />
          ) : null}
          {currentCycles ? <KeyQuotaCyclesView result={currentCycles} /> : null}
        </>
      ) : (
        <p className="text-sm text-muted-foreground">{text.loading}</p>
      )}
    </section>
  );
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
      <h3 className="text-sm font-medium">{text.title}</h3>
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

function cycleKeySummary(cycle: StoredCycle, text: Copy) {
  const parts = cycle.keys.map((key) => `${keyLabel(key, text)} ${percent(key.points)}`);
  if (cycle.externalPoints > 0) parts.push(`${text.external} ${percent(cycle.externalPoints)}`);
  if (cycle.pendingPoints > 0) parts.push(`${text.pending} ${percent(cycle.pendingPoints)}`);
  if (cycle.startPercent > 0) parts.push(`${text.before} ${percent(cycle.startPercent)}`);
  return parts.join(" · ");
}

const numericCell = "text-right font-mono text-xs tabular-nums";

export function KeyQuotaCyclesView({ result }: { result: KeyUsageCyclesResult }) {
  const { i18n } = useLingui();
  const text: Copy = i18n.locale === "zh" ? copy.zh : copy.en;

  if ("error" in result) {
    return (
      <p className="text-xs text-muted-foreground">
        {text.cyclesFailed}: {result.error}
      </p>
    );
  }
  const { recordedAt, cycles } = result.cycles;

  return (
    <section className="min-w-0 rounded-lg border p-4">
      <h3 className="text-sm font-medium">{text.pastTitle}</h3>
      {recordedAt === null ? (
        <p className="mt-1 text-xs text-muted-foreground">{text.notRecorded}</p>
      ) : null}
      {cycles.length === 0 ? (
        <p className="mt-1 text-xs text-muted-foreground">{text.noCycles}</p>
      ) : (
        <div className="mt-3 flex flex-col gap-2">
          {cycles.map((cycle) => (
            <details key={cycle.firstSampleAt} className="min-w-0 rounded-md border">
              <summary className="cursor-pointer px-3 py-2 text-xs">
                <span className="font-medium">
                  {formatDate(cycle.cycleStartedAt)} → {formatDate(cycle.observedAt)}
                </span>
                <span className="font-mono tabular-nums"> · {percent(cycle.usedPercent)}</span>
                {cycle.closed ? null : (
                  <span className="ml-2 rounded border px-1.5 py-0.5 text-muted-foreground">
                    {text.inProgress}
                  </span>
                )}
                <span className="mt-1 block text-muted-foreground">
                  {cycleKeySummary(cycle, text)}
                </span>
              </summary>
              <div className="w-full min-w-0 max-w-full overflow-x-auto border-t">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{text.key}</TableHead>
                      <TableHead>{text.model}</TableHead>
                      <TableHead className="text-right">{text.share}</TableHead>
                      <TableHead className="text-right">{text.requests}</TableHead>
                      <TableHead className="text-right">{text.uncachedInput}</TableHead>
                      <TableHead className="text-right">{text.cachedInput}</TableHead>
                      <TableHead className="text-right">{text.output}</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {cycle.keys.flatMap((key) =>
                      key.models.map((model) => (
                        <TableRow key={`${key.apiKeyId}:${model.model}:${model.serviceTier}`}>
                          <TableCell className="max-w-48 truncate">{keyLabel(key, text)}</TableCell>
                          <TableCell className="font-mono text-xs">
                            {model.serviceTier
                              ? `${model.model} [${model.serviceTier}]`
                              : model.model}
                          </TableCell>
                          <TableCell className={numericCell}>{percent(model.points)}</TableCell>
                          <TableCell className={numericCell}>{model.requests}</TableCell>
                          <TableCell className={numericCell}>
                            {tokens(model.uncachedInputTokens)}
                          </TableCell>
                          <TableCell className={numericCell}>
                            {tokens(model.cachedInputTokens)}
                          </TableCell>
                          <TableCell className={numericCell}>
                            {tokens(model.outputTokens)}
                          </TableCell>
                        </TableRow>
                      )),
                    )}
                  </TableBody>
                </Table>
              </div>
            </details>
          ))}
        </div>
      )}
    </section>
  );
}
