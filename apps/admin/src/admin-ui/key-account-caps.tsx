// Fork-local: per-key caps on a Codex account's weekly quota, shown on the Key
// quota page. Self-contained like key-quota-usage.tsx: it calls its endpoints
// with fetch instead of the generated SDK, and keeps its English and Chinese
// copy here instead of in the Lingui catalogs.
import { useState } from "react";
import { useLingui } from "@lingui/react";
import { Trash2Icon } from "lucide-react";

import { getStoredToken } from "../api";
import { formatDate } from "./helpers";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

export type KeyCap = {
  apiKeyId: string;
  /** null when the key has been deleted. */
  name: string | null;
  /** Share of the account's weekly quota, in percent. */
  maxPercent: number;
  enabled: boolean;
  /** The key's share of the current cycle, in percent; 0 without a current cycle. */
  usedPercent: number;
  /** Enabled and reached: the account is not offered to the key until the cycle resets. */
  stopped: boolean;
  updatedAt: string;
};

export type CapCycle = {
  cycleStartedAt: string;
  cycleResetAt: string;
  observedAt: string;
  usedPercent: number;
  /** Part of usedPercent used before the cycle began; no key's share. */
  startPercent: number;
};

export type KeyCapsResponse = {
  accountId: string;
  /** null when no cycle of the account is current in the stored history. */
  cycle: CapCycle | null;
  caps: KeyCap[];
  /** Every API key, to choose from when adding a cap. */
  keys: { id: string; name: string; isActive: boolean }[];
};

export type KeyCapsResult = { caps: KeyCapsResponse } | { error: string };

const copy = {
  en: {
    title: "Caps",
    body: "Once a key's share of this account's current cycle reaches its cap, the relay stops sending the key's requests to this account until the account's quota grows again, even if the account has quota left. With the switch off, the cap is kept but the key is not limited.",
    cycle: (used: string, before: string | null, reset: string, observed: string) =>
      `From the recorded cycle: account used ${used}${before ? ` (${before} of it before this cycle began)` : ""} · resets ${reset} · recorded up to ${observed}`,
    noCycle:
      "No current cycle is recorded for this account, so no key is stopped. A new cycle is recorded once it reaches 1%.",
    lag: "Figures follow the recorded cycles, so they lag by a minute or two. Whenever the account's quota grows (a reset, on schedule or early, or quota coming back part-way), a new cycle begins, every key starts over from zero and stopped keys may use the account again: at the reset time when it is on schedule, otherwise within a few minutes of a quota sample showing it. Connections that are already open keep their account.",
    key: "API key",
    used: "Used this cycle",
    cap: "Cap",
    applies: "On",
    status: "Status",
    stopped: (reset: string) => `Stopped until ${reset}`,
    below: "Below cap",
    off: "Off",
    save: "Save",
    remove: "Remove cap",
    toggle: (key: string) => `Apply the cap of ${key}`,
    capOf: (key: string) => `Cap of ${key}, in percent`,
    deleted: (id: string) => `Deleted key ${id}`,
    none: "No caps on this account. Keys without a cap are not limited.",
    addKey: "Key to cap",
    addPercent: "Cap in percent",
    add: "Add cap",
    noKeysLeft: "Every key already has a cap on this account.",
    invalid: "Enter a cap above 0 and at most 100.",
    overbooked: (total: string) =>
      `The caps that are on add up to ${total}, more than the whole account.`,
    failed: "Could not load caps",
    saveFailed: "Could not save",
  },
  zh: {
    title: "份额上限",
    body: "Key 在本账号本周期分到的用量达到上限后，本服务不再把这个 Key 的请求发到这个账号，直到账号额度再变多；账号还有余量也一样。关掉开关后上限保留，但这个 Key 不受限制。",
    cycle: (used: string, before: string | null, reset: string, observed: string) =>
      `按已记录的周期：账号已用 ${used}${before ? `（其中 ${before} 是本周期开始前用的）` : ""} · ${reset} 重置 · 记录到 ${observed}`,
    noCycle: "该账号目前没有已记录的当前周期，没有 Key 被停用。新周期用到 1% 后才会记录。",
    lag: "数字来自已记录的周期，会滞后一两分钟。账号额度只要变多（按时重置、提前重置，或中途返还一部分），就开始新周期，每个 Key 从零算，已停的 Key 可以再用这个账号：按时重置的到重置时间恢复，其他情况在额度取样看到后几分钟内恢复。已经建立的连接继续使用原账号。",
    key: "API Key",
    used: "本周期已用",
    cap: "上限",
    applies: "启用",
    status: "状态",
    stopped: (reset: string) => `已停，${reset} 恢复`,
    below: "未到上限",
    off: "已关闭",
    save: "保存",
    remove: "删除上限",
    toggle: (key: string) => `启用 ${key} 的上限`,
    capOf: (key: string) => `${key} 的上限（百分比）`,
    deleted: (id: string) => `已删除的 Key ${id}`,
    none: "该账号还没有设上限。没有上限的 Key 不受限制。",
    addKey: "要设上限的 Key",
    addPercent: "上限（百分比）",
    add: "添加上限",
    noKeysLeft: "所有 Key 在该账号上都已设上限。",
    invalid: "上限要大于 0，且不超过 100。",
    overbooked: (total: string) => `已启用的上限合计 ${total}，超过了整个账号。`,
    failed: "无法加载上限",
    saveFailed: "保存失败",
  },
};

type Copy = typeof copy.en;

function percent(value: number) {
  return `${value.toFixed(1)}%`;
}

/** A cap typed by the admin, or null when it is not above 0 and at most 100. */
export function parsePercent(text: string): number | null {
  const value = Number(text.trim());
  return text.trim() !== "" && Number.isFinite(value) && value > 0 && value <= 100 ? value : null;
}

/** Sends one request to the caps endpoints; resolves to { error } instead of rejecting. */
function requestCaps(url: string, init: RequestInit = {}): Promise<KeyCapsResult> {
  const headers: Record<string, string> = { Authorization: `Bearer ${getStoredToken() ?? ""}` };
  if (init.body) headers["Content-Type"] = "application/json";
  return fetch(url, { ...init, headers })
    .then(async (response) => {
      if (!response.ok) {
        // The server explains a refusal in { error: { message } }.
        const body = (await response.json().catch(() => null)) as {
          error?: { message?: string };
        } | null;
        throw new Error(body?.error?.message ?? `${response.status} ${response.statusText}`);
      }
      return { caps: (await response.json()) as KeyCapsResponse };
    })
    .catch((cause: unknown) => ({
      error: cause instanceof Error ? cause.message : String(cause),
    }));
}

/** Fetches the account's caps, or returns null without fetching when no account is chosen. */
export function loadKeyCaps(accountId: string | undefined): Promise<KeyCapsResult> | null {
  if (!accountId) {
    return null;
  }
  return requestCaps(`/admin/api/key-account-caps?account=${encodeURIComponent(accountId)}`);
}

/** Sets the key's cap on the account, or removes it with null; answers with the account's caps. */
export function saveKeyCap(
  accountId: string,
  apiKeyId: string,
  cap: { maxPercent: number; enabled: boolean } | null,
): Promise<KeyCapsResult> {
  const url = `/admin/api/key-account-caps/${encodeURIComponent(accountId)}/${encodeURIComponent(apiKeyId)}`;
  return cap
    ? requestCaps(url, { method: "PUT", body: JSON.stringify(cap) })
    : requestCaps(url, { method: "DELETE" });
}

function keyLabel(cap: KeyCap, text: Copy) {
  return cap.name ?? text.deleted(cap.apiKeyId.slice(0, 8));
}

export function KeyCapsView({
  result,
  onSaved,
}: {
  result: KeyCapsResult;
  /** Receives the account's caps after a change. */
  onSaved: (caps: KeyCapsResponse) => void;
}) {
  const { i18n } = useLingui();
  const text: Copy = i18n.locale === "zh" ? copy.zh : copy.en;
  // Typed but not yet saved caps, by key.
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [newKey, setNewKey] = useState("");
  const [newPercent, setNewPercent] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);

  if ("error" in result) {
    return (
      <p className="text-xs text-muted-foreground">
        {text.failed}: {result.error}
      </p>
    );
  }
  const { accountId, cycle, caps, keys } = result.caps;
  const capped = new Set(caps.map((cap) => cap.apiKeyId));
  const addable = keys.filter((key) => key.isActive && !capped.has(key.id));
  const enabledTotal = caps
    .filter((cap) => cap.enabled)
    .reduce((total, cap) => total + cap.maxPercent, 0);

  const save = (apiKeyId: string, cap: { maxPercent: number; enabled: boolean } | null) => {
    setBusy(true);
    setFailure(null);
    void saveKeyCap(accountId, apiKeyId, cap).then((outcome) => {
      setBusy(false);
      if ("error" in outcome) {
        setFailure(outcome.error);
        return;
      }
      setDrafts(({ [apiKeyId]: _saved, ...rest }) => rest);
      onSaved(outcome.caps);
    });
  };
  const add = () => {
    const maxPercent = parsePercent(newPercent);
    if (!newKey || maxPercent === null) {
      setFailure(text.invalid);
      return;
    }
    save(newKey, { maxPercent, enabled: true });
    setNewKey("");
    setNewPercent("");
  };

  return (
    <section className="min-w-0 rounded-lg border p-4">
      <h3 className="text-sm font-medium">{text.title}</h3>
      <p className="mt-1 text-xs text-muted-foreground">{text.body}</p>
      <p className="mt-1 text-xs text-muted-foreground">
        {cycle
          ? text.cycle(
              percent(cycle.usedPercent),
              cycle.startPercent > 0 ? percent(cycle.startPercent) : null,
              formatDate(cycle.cycleResetAt),
              formatDate(cycle.observedAt),
            )
          : text.noCycle}
      </p>
      {caps.length === 0 ? (
        <p className="mt-3 text-xs text-muted-foreground">{text.none}</p>
      ) : (
        <div className="mt-3 w-full min-w-0 max-w-full overflow-x-auto rounded-md border">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{text.key}</TableHead>
                <TableHead className="text-right">{text.used}</TableHead>
                <TableHead>{text.cap}</TableHead>
                <TableHead>{text.applies}</TableHead>
                <TableHead>{text.status}</TableHead>
                <TableHead />
              </TableRow>
            </TableHeader>
            <TableBody>
              {caps.map((cap) => {
                const label = keyLabel(cap, text);
                const draft = drafts[cap.apiKeyId] ?? String(cap.maxPercent);
                const typed = parsePercent(draft);
                const changed = draft !== String(cap.maxPercent);
                return (
                  <TableRow key={cap.apiKeyId}>
                    <TableCell className="max-w-48 truncate">{label}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">
                      {percent(cap.usedPercent)}
                    </TableCell>
                    <TableCell>
                      <form
                        className="flex items-center gap-2"
                        onSubmit={(event) => {
                          event.preventDefault();
                          if (typed !== null)
                            save(cap.apiKeyId, { maxPercent: typed, enabled: cap.enabled });
                        }}
                      >
                        <Input
                          type="number"
                          inputMode="decimal"
                          min={0}
                          max={100}
                          step="any"
                          value={draft}
                          aria-label={text.capOf(label)}
                          aria-invalid={typed === null}
                          className="w-20 font-mono text-xs tabular-nums"
                          onChange={(event) => {
                            const value = event.target.value;
                            setDrafts((current) => ({ ...current, [cap.apiKeyId]: value }));
                          }}
                        />
                        <span className="text-xs text-muted-foreground">%</span>
                        {changed ? (
                          <Button
                            type="submit"
                            size="sm"
                            variant="outline"
                            disabled={busy || typed === null}
                          >
                            {text.save}
                          </Button>
                        ) : null}
                      </form>
                    </TableCell>
                    <TableCell>
                      <Switch
                        checked={cap.enabled}
                        disabled={busy}
                        aria-label={text.toggle(label)}
                        onCheckedChange={(enabled) =>
                          save(cap.apiKeyId, { maxPercent: cap.maxPercent, enabled })
                        }
                      />
                    </TableCell>
                    <TableCell className="text-xs">
                      {!cap.enabled ? (
                        <span className="text-muted-foreground">{text.off}</span>
                      ) : cap.stopped && cycle ? (
                        <Badge variant="destructive">
                          {text.stopped(formatDate(cycle.cycleResetAt))}
                        </Badge>
                      ) : (
                        <span className="text-muted-foreground">{text.below}</span>
                      )}
                    </TableCell>
                    <TableCell className="text-right">
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        disabled={busy}
                        aria-label={text.remove}
                        title={text.remove}
                        onClick={() => save(cap.apiKeyId, null)}
                      >
                        <Trash2Icon />
                      </Button>
                    </TableCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        </div>
      )}
      {addable.length === 0 ? (
        caps.length > 0 ? (
          <p className="mt-3 text-xs text-muted-foreground">{text.noKeysLeft}</p>
        ) : null
      ) : (
        <form
          className="mt-3 flex flex-wrap items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            add();
          }}
        >
          <Select value={newKey} onValueChange={setNewKey}>
            <SelectTrigger aria-label={text.addKey} className="min-w-40">
              <SelectValue placeholder={text.addKey} />
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                {addable.map((key) => (
                  <SelectItem key={key.id} value={key.id}>
                    {key.name}
                  </SelectItem>
                ))}
              </SelectGroup>
            </SelectContent>
          </Select>
          <Input
            type="number"
            inputMode="decimal"
            min={0}
            max={100}
            step="any"
            value={newPercent}
            placeholder={text.addPercent}
            aria-label={text.addPercent}
            className="w-32 font-mono text-xs tabular-nums"
            onChange={(event) => setNewPercent(event.target.value)}
          />
          <span className="text-xs text-muted-foreground">%</span>
          <Button type="submit" size="sm" disabled={busy || !newKey}>
            {text.add}
          </Button>
        </form>
      )}
      {enabledTotal > 100 ? (
        <p className="mt-3 text-xs text-destructive">{text.overbooked(percent(enabledTotal))}</p>
      ) : null}
      {failure ? (
        <p className="mt-3 text-xs text-destructive">
          {text.saveFailed}: {failure}
        </p>
      ) : null}
      <p className="mt-3 text-xs text-muted-foreground">{text.lag}</p>
    </section>
  );
}
