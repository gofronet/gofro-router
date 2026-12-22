import type { HistoryPoint } from "../domain/models";

export function timeMs(timestamp: number): number {
  return timestamp < 1e12 ? timestamp * 1000 : timestamp;
}

export function recentHistory(history: HistoryPoint[], minutes: number): HistoryPoint[] {
  const latest = history.at(-1);
  if (!latest || minutes === 0) return history;
  const start = timeMs(latest.timestamp) - minutes * 60_000;
  return history.filter(point => timeMs(point.timestamp) >= start);
}
