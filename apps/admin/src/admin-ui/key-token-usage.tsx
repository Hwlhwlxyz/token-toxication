// Fork-local page: the tokens sent through each Codex subscription account, by
// key, model and cycle, and how much use one percentage point of the weekly
// quota has bought for each model.
//
// It reads the cycles the server stores (see key-quota-usage.tsx for the
// per-key share of the quota) and, like that page, keeps its copy here instead
// of in the Lingui catalogs so syncing with upstream rarely conflicts.
import { useEffect, useState } from "react";
import { useLingui } from "@lingui/react";
import { RefreshCwIcon } from "lucide-react";

import { formatDate } from "./helpers";
import {
  CodexAccountSelect,
  loadKeyUsageCycles,
  useCodexAccount,
  type AccountOption,
  type KeyUsageCyclesResult,
  type StoredCycle,
} from "./key-quota-usage";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableBody,
  TableCell,
  TableFooter,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

/** Below this many points a model's rate is mostly rounding, so it is not shown. */
export const MIN_RATE_POINTS = 5;

const copy = {
  en: {
    pageTitle: "Token usage",
    pageBody:
      "Tokens each API key sent through a Codex account, by model and weekly cycle, and how much use one point of the weekly quota buys.",
    account: "Account",
    refresh: "Refresh",
    loading: "Loading…",
    noAccounts:
      "No Codex subscription account yet. Token usage is tracked for Codex subscription accounts only.",
    failed: "Could not load token usage",
    noCycles: "No cycles recorded yet.",
    notRecorded:
      "The usage recorder has not run since the server started, so these figures may be out of date.",
    currentTitle: "Current cycle",
    currentSummary: (started: string, used: string, reset: string, observed: string) =>
      `Started ${started} · ${used} used · resets ${reset} · recorded up to ${observed}`,
    noCurrent: "No cycle is in progress.",
    key: "API key",
    model: "Model",
    requests: "Requests",
    uncachedInput: "Uncached input",
    cachedInput: "Cached input",
    output: "Output",
    share: "Weekly quota",
    total: "Total",
    deleted: (id: string) => `Deleted key ${id}`,
    external: "Outside this relay",
    before: "Used before this cycle began",
    pending: "Not attributed yet",
    ratesTitle: "What one percent of the weekly quota buys",
    ratesBody: (cycles: number) =>
      `Measured over ${cycles} recorded cycle(s), from the spans in which only one model and tier ran.`,
    spans: "Spans",
    points: "Points",
    perPoint: "Per 1%",
    credits: "Credits",
    tooFew: `Fewer than ${MIN_RATE_POINTS} points: not enough to estimate`,
    noRates: "No span yet in which a single model ran.",
    ratesNote:
      "Per 1% is the average sent per point the account's weekly percentage rose: the three kinds of token were sent together, so each one alone buys more than shown. Credits are the same tokens at the prices in the weights file. Spans with several models, spans still in progress, use outside this relay and use after the account reached 100% are left out. Quiet stretches without a rise are merged before this count, and a merged stretch with several models is left out whole, so tokens per 1% may read low, most for models that rarely move the percentage. Upstream reports whole percentages, so a model with few points is unreliable.",
    cyclesTitle: "Cycles",
    cycle: "Cycle",
    used: "Used",
    status: "Status",
    inProgress: "In progress",
    ended: "Ended",
    cyclesNote:
      "Tokens are those sent by this relay's keys. Use of the account outside the relay counts toward Used but has no tokens here.",
  },
  zh: {
    pageTitle: "Token 用量",
    pageBody:
      "各 API Key 通过 Codex 账号发送的 token，按模型和周期统计；以及 1% 周额度大约对应多少用量。",
    account: "账号",
    refresh: "刷新",
    loading: "加载中…",
    noAccounts: "还没有 Codex 订阅账号。Token 用量只统计 Codex 订阅账号。",
    failed: "无法加载 Token 用量",
    noCycles: "还没有记录到周期。",
    notRecorded: "服务启动后用量记录任务还没有运行过，下面的数字可能不是最新的。",
    currentTitle: "当前周期",
    currentSummary: (started: string, used: string, reset: string, observed: string) =>
      `${started} 开始 · 已用 ${used} · ${reset} 重置 · 记录到 ${observed}`,
    noCurrent: "当前没有进行中的周期。",
    key: "API Key",
    model: "模型",
    requests: "请求数",
    uncachedInput: "未缓存输入",
    cachedInput: "缓存输入",
    output: "输出",
    share: "占周额度",
    total: "合计",
    deleted: (id: string) => `已删除的 Key ${id}`,
    external: "本服务之外的用量",
    before: "本周期开始前已用",
    pending: "暂未归属",
    ratesTitle: "1% 周额度大约对应多少用量",
    ratesBody: (cycles: number) =>
      `根据已记录的 ${cycles} 个周期实测，只取只有一个模型（同一档位）在用的时段。`,
    spans: "时段数",
    points: "点数",
    perPoint: "每 1%",
    credits: "Credits",
    tooFew: `不足 ${MIN_RATE_POINTS} 个点，样本太少，不估算`,
    noRates: "还没有只有一个模型在用的时段。",
    ratesNote:
      "“每 1%”是账号周额度每涨 1 个百分点，平均发送了多少 token。三类 token 是一起发送的，所以只发其中一类时，1% 能发的比表中多。Credits 是同样的 token 按权重文件里的单价估算的消耗。几个模型混用的时段、还没结束的时段、本服务之外的用量、账号用到 100% 之后的用量都不计入。相邻的无涨幅时段先合并再统计，合并后混了多个模型的整段不计入，所以“每 1%”可能偏低，很少让百分比上涨的模型偏得最多。上游只给整数百分比，点数少的模型误差大。",
    cyclesTitle: "各周期合计",
    cycle: "周期",
    used: "已用",
    status: "状态",
    inProgress: "进行中",
    ended: "已结束",
    cyclesNote:
      "token 只统计本服务各 Key 发送的；在本服务之外直接使用账号的部分计入“已用”，但这里没有它的 token。",
  },
};

type Copy = typeof copy.en;

const numericCell = "text-right tabular-nums";

function tokens(count: number) {
  return Math.round(count).toLocaleString("en-US");
}

function percent(points: number) {
  return `${points.toFixed(1)}%`;
}

function modelLabel(model: string, serviceTier: string) {
  return serviceTier ? `${model} [${serviceTier}]` : model;
}

type Totals = {
  requests: number;
  uncachedInputTokens: number;
  cachedInputTokens: number;
  outputTokens: number;
};

function addTotals(total: Totals, part: Totals) {
  total.requests += part.requests;
  total.uncachedInputTokens += part.uncachedInputTokens;
  total.cachedInputTokens += part.cachedInputTokens;
  total.outputTokens += part.outputTokens;
}

function cycleTotals(cycle: StoredCycle): Totals {
  const total = { requests: 0, uncachedInputTokens: 0, cachedInputTokens: 0, outputTokens: 0 };
  for (const key of cycle.keys) addTotals(total, key);
  return total;
}

export type ModelRateRow = Totals & {
  model: string;
  serviceTier: string;
  spans: number;
  points: number;
  cost: number;
};

/** Sums each model and tier's rates over the cycles, largest `points` first. */
export function sumModelRates(cycles: readonly StoredCycle[]): ModelRateRow[] {
  const rows = new Map<string, ModelRateRow>();
  for (const cycle of cycles) {
    for (const rate of cycle.modelRates ?? []) {
      const id = `${rate.model}\u0000${rate.serviceTier}`;
      const row = rows.get(id) ?? {
        model: rate.model,
        serviceTier: rate.serviceTier,
        spans: 0,
        points: 0,
        cost: 0,
        requests: 0,
        uncachedInputTokens: 0,
        cachedInputTokens: 0,
        outputTokens: 0,
      };
      row.spans += rate.spans;
      row.points += rate.points;
      row.cost += rate.cost;
      addTotals(row, rate);
      rows.set(id, row);
    }
  }
  return [...rows.values()].sort((left, right) => right.points - left.points);
}

function CurrentCycleView({ cycle, text }: { cycle: StoredCycle | undefined; text: Copy }) {
  if (!cycle) {
    return <p className="mt-1 text-xs text-muted-foreground">{text.noCurrent}</p>;
  }
  const total = cycleTotals(cycle);
  // Use the relay cannot pin on a key: listed only when there is some.
  const unattributed = [
    { label: text.external, points: cycle.externalPoints },
    { label: text.pending, points: cycle.pendingPoints },
    { label: text.before, points: cycle.startPercent },
  ].filter((row) => row.points > 0);
  const sharedOut =
    cycle.keys.reduce((sum, key) => sum + key.points, 0) +
    unattributed.reduce((sum, row) => sum + row.points, 0);
  const rows = cycle.keys.flatMap((key) =>
    key.models.map((model) => ({
      id: `${key.apiKeyId}:${model.model}:${model.serviceTier}`,
      key: key.name ?? text.deleted(key.apiKeyId.slice(0, 8)),
      model: modelLabel(model.model, model.serviceTier),
      usage: model,
    })),
  );
  return (
    <>
      <p className="mt-1 text-xs text-muted-foreground">
        {text.currentSummary(
          formatDate(cycle.cycleStartedAt),
          percent(cycle.usedPercent),
          formatDate(cycle.cycleResetAt),
          formatDate(cycle.observedAt),
        )}
      </p>
      <Table className="mt-2">
        <TableHeader>
          <TableRow>
            <TableHead>{text.key}</TableHead>
            <TableHead>{text.model}</TableHead>
            <TableHead className="text-right">{text.requests}</TableHead>
            <TableHead className="text-right">{text.uncachedInput}</TableHead>
            <TableHead className="text-right">{text.cachedInput}</TableHead>
            <TableHead className="text-right">{text.output}</TableHead>
            <TableHead className="text-right">{text.share}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((row) => (
            <TableRow key={row.id}>
              <TableCell className="max-w-48 truncate">{row.key}</TableCell>
              <TableCell className="font-mono text-xs">{row.model}</TableCell>
              <TableCell className={numericCell}>{row.usage.requests}</TableCell>
              <TableCell className={numericCell}>{tokens(row.usage.uncachedInputTokens)}</TableCell>
              <TableCell className={numericCell}>{tokens(row.usage.cachedInputTokens)}</TableCell>
              <TableCell className={numericCell}>{tokens(row.usage.outputTokens)}</TableCell>
              <TableCell className={numericCell}>{percent(row.usage.points)}</TableCell>
            </TableRow>
          ))}
          {unattributed.map((row) => (
            <TableRow key={row.label} className="text-muted-foreground">
              <TableCell colSpan={6}>{row.label}</TableCell>
              <TableCell className={numericCell}>{percent(row.points)}</TableCell>
            </TableRow>
          ))}
        </TableBody>
        <TableFooter>
          <TableRow>
            <TableCell colSpan={2}>{text.total}</TableCell>
            <TableCell className={numericCell}>{total.requests}</TableCell>
            <TableCell className={numericCell}>{tokens(total.uncachedInputTokens)}</TableCell>
            <TableCell className={numericCell}>{tokens(total.cachedInputTokens)}</TableCell>
            <TableCell className={numericCell}>{tokens(total.outputTokens)}</TableCell>
            <TableCell className={numericCell}>{percent(sharedOut)}</TableCell>
          </TableRow>
        </TableFooter>
      </Table>
    </>
  );
}

function ModelRatesView({ cycles, text }: { cycles: readonly StoredCycle[]; text: Copy }) {
  const rows = sumModelRates(cycles);
  const perPoint = (value: number, points: number) => tokens(value / points);
  return (
    <>
      <p className="mt-1 text-xs text-muted-foreground">{text.ratesBody(cycles.length)}</p>
      {rows.length === 0 ? (
        <p className="mt-1 text-xs text-muted-foreground">{text.noRates}</p>
      ) : (
        <Table className="mt-2">
          <TableHeader>
            <TableRow>
              <TableHead rowSpan={2}>{text.model}</TableHead>
              <TableHead rowSpan={2} className="text-right">
                {text.spans}
              </TableHead>
              <TableHead rowSpan={2} className="text-right">
                {text.points}
              </TableHead>
              <TableHead colSpan={4} className="text-center">
                {text.perPoint}
              </TableHead>
            </TableRow>
            <TableRow>
              <TableHead className="text-right">{text.uncachedInput}</TableHead>
              <TableHead className="text-right">{text.cachedInput}</TableHead>
              <TableHead className="text-right">{text.output}</TableHead>
              <TableHead className="text-right">{text.credits}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map((row) => {
              const estimated = row.points >= MIN_RATE_POINTS;
              return (
                <TableRow
                  key={`${row.model}:${row.serviceTier}`}
                  className={estimated ? undefined : "text-muted-foreground"}
                >
                  <TableCell className="font-mono text-xs">
                    {modelLabel(row.model, row.serviceTier)}
                  </TableCell>
                  <TableCell className={numericCell}>{row.spans}</TableCell>
                  <TableCell className={numericCell}>{row.points.toFixed(0)}</TableCell>
                  {estimated ? (
                    <>
                      <TableCell className={numericCell}>
                        {perPoint(row.uncachedInputTokens, row.points)}
                      </TableCell>
                      <TableCell className={numericCell}>
                        {perPoint(row.cachedInputTokens, row.points)}
                      </TableCell>
                      <TableCell className={numericCell}>
                        {perPoint(row.outputTokens, row.points)}
                      </TableCell>
                      <TableCell className={numericCell}>
                        {perPoint(row.cost, row.points)}
                      </TableCell>
                    </>
                  ) : (
                    <TableCell colSpan={4} className="text-right text-xs">
                      {text.tooFew}
                    </TableCell>
                  )}
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
      <p className="mt-3 text-xs text-muted-foreground">{text.ratesNote}</p>
    </>
  );
}

function CycleTotalsView({ cycles, text }: { cycles: readonly StoredCycle[]; text: Copy }) {
  return (
    <>
      <Table className="mt-2">
        <TableHeader>
          <TableRow>
            <TableHead>{text.cycle}</TableHead>
            <TableHead className="text-right">{text.used}</TableHead>
            <TableHead className="text-right">{text.requests}</TableHead>
            <TableHead className="text-right">{text.uncachedInput}</TableHead>
            <TableHead className="text-right">{text.cachedInput}</TableHead>
            <TableHead className="text-right">{text.output}</TableHead>
            <TableHead>{text.status}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {cycles.map((cycle) => {
            const total = cycleTotals(cycle);
            return (
              <TableRow key={cycle.firstSampleAt}>
                <TableCell className="text-xs">
                  {formatDate(cycle.cycleStartedAt)} – {formatDate(cycle.observedAt)}
                </TableCell>
                <TableCell className={numericCell}>{percent(cycle.usedPercent)}</TableCell>
                <TableCell className={numericCell}>{total.requests}</TableCell>
                <TableCell className={numericCell}>{tokens(total.uncachedInputTokens)}</TableCell>
                <TableCell className={numericCell}>{tokens(total.cachedInputTokens)}</TableCell>
                <TableCell className={numericCell}>{tokens(total.outputTokens)}</TableCell>
                <TableCell className="text-xs">
                  {cycle.closed ? text.ended : text.inProgress}
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
      <p className="mt-3 text-xs text-muted-foreground">{text.cyclesNote}</p>
    </>
  );
}

export function KeyTokenUsageView({ result }: { result: KeyUsageCyclesResult }) {
  const { i18n } = useLingui();
  const text: Copy = i18n.locale === "zh" ? copy.zh : copy.en;
  if ("error" in result) {
    return (
      <p className="text-sm text-destructive">
        {text.failed}: {result.error}
      </p>
    );
  }
  const { cycles, recordedAt } = result.cycles;
  const heading = (title: string) => <h3 className="text-sm font-medium">{title}</h3>;
  return (
    <>
      {recordedAt === null ? (
        <p className="text-xs text-muted-foreground">{text.notRecorded}</p>
      ) : null}
      {cycles.length === 0 ? (
        <p className="text-sm text-muted-foreground">{text.noCycles}</p>
      ) : (
        <>
          <div className="min-w-0">
            {heading(text.currentTitle)}
            <CurrentCycleView cycle={cycles.find((cycle) => !cycle.closed)} text={text} />
          </div>
          <div className="min-w-0">
            {heading(text.ratesTitle)}
            <ModelRatesView cycles={cycles} text={text} />
          </div>
          <div className="min-w-0">
            {heading(text.cyclesTitle)}
            <CycleTotalsView cycles={cycles} text={text} />
          </div>
        </>
      )}
    </>
  );
}

/** The page: one Codex subscription account at a time, chosen with `?account=`. */
export function KeyTokenPage({ accounts }: { accounts: readonly AccountOption[] }) {
  const { i18n } = useLingui();
  const text: Copy = i18n.locale === "zh" ? copy.zh : copy.en;
  const [refreshes, setRefreshes] = useState(0);
  const { options, account, choose } = useCodexAccount(accounts);
  const accountId = account?.id;

  // Remember which account a result belongs to, so another account's is never shown.
  const [loaded, setLoaded] = useState<{
    accountId: string;
    refreshes: number;
    result: KeyUsageCyclesResult;
  } | null>(null);

  useEffect(() => {
    const request = loadKeyUsageCycles(accountId);
    if (!request || !accountId) {
      return;
    }
    let cancelled = false;
    void request.then((result) => {
      if (!cancelled) setLoaded({ accountId, refreshes, result });
    });
    return () => {
      cancelled = true;
    };
  }, [accountId, refreshes]);

  const current = loaded && loaded.accountId === accountId ? loaded : null;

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
        <KeyTokenUsageView result={current.result} />
      ) : (
        <p className="text-sm text-muted-foreground">{text.loading}</p>
      )}
    </section>
  );
}
