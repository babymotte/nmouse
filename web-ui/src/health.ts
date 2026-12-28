/* The health of senders and receivers in words, as reported by their devices (BCP-008). */
import { state } from "./state";
import type { CounterView } from "./types/CounterView";
import type { Domain } from "./types/Domain";
import type { Health } from "./types/Health";
import type { StatusView } from "./types/StatusView";

export const HEALTH: Record<Health, string> = {
  inactive: "inactive",
  notUsed: "not used",
  healthy: "healthy",
  partiallyHealthy: "partially healthy",
  unhealthy: "unhealthy",
  unknown: "unknown",
};

export const DOMAIN: Record<Domain, string> = {
  link: "Network link",
  connection: "Reception",
  transmission: "Transmission",
  synchronization: "Synchronization",
  stream: "Stream",
  essence: "Signal",
};

const COUNTER: Record<CounterView["kind"], string> = {
  lostPackets: "Lost packets",
  latePackets: "Late packets",
  transmissionErrors: "Transmission errors",
};

export type Problem = { isSevere: boolean; text: string };

/** What is wrong with a sender or receiver, `null` if nothing is or if it isn't known. */
export function problemOf(id: string): Problem | null {
  const status = state.statuses[id];
  if (
    status?.health !== "unhealthy" &&
    status?.health !== "partiallyHealthy"
  ) {
    return null;
  }
  const name = status.health === "unhealthy" ? "Unhealthy" : "Partially healthy";
  return {
    isSevere: status.health === "unhealthy",
    text: status.message ? `${name}: ${status.message}` : name,
  };
}

/** The counters by kind, there may be one for each network interface. */
export function countersOf(status: StatusView) {
  const kinds = new Map<CounterView["kind"], CounterView[]>();
  for (const counter of status.counters) {
    kinds.set(counter.kind, [...(kinds.get(counter.kind) ?? []), counter]);
  }
  return [...kinds].map(([kind, all]) => ({
    name: COUNTER[kind],
    value: all.reduce((sum, it) => sum + it.value, 0),
    details: all
      .map((it) =>
        [`${it.name}: ${it.value}`, it.description].filter(Boolean).join("\n"),
      )
      .join("\n\n"),
  }));
}

/** Whether there is something about the past that can be reset. */
export const hasHistory = (status: StatusView) =>
  !!status.message ||
  status.domains.some((it) => it.message || it.transitions > 0) ||
  status.counters.some((it) => it.value > 0);
