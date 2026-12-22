import assert from "node:assert/strict";
import { connectionCount } from "../format";
import { recentHistory, timeMs } from "./traffic";

declare function test(name: string, run: () => void): void;

const point = (timestamp: number) => ({ timestamp, rx_bps: 3, tx_bps: 4 });

test("the traffic range is based on time, even with irregular polling and clock skew", () => {
  const end = 1_715_000_000;
  const points = [370, 300, 267, 83, 60, 3, 0].map(age => point(end - age));
  assert.deepEqual(recentHistory(points, 1), points.slice(-3));
  assert.deepEqual(recentHistory(points, 5), points.slice(1));
  assert.deepEqual(recentHistory(points, 0), points);
  assert.equal(points.length, 7);
});

test("traffic supports empty and single-sample histories and millisecond timestamps", () => {
  const end = 1_715_000_000_000;
  assert.equal(timeMs(end), timeMs(end / 1000));
  assert.deepEqual(recentHistory([], 1), []);
  assert.deepEqual(recentHistory([point(end)], 1), [point(end)]);
  assert.deepEqual(recentHistory([point(end - 60_001), point(end - 60_000), point(end)], 1),
    [point(end - 60_000), point(end)]);
});

test("Core connection counts follow Russian plural rules", () => {
  assert.deepEqual([0, 1, 2, 8, 11, 12, 21, 24].map(connectionCount), [
    "0 соединений", "1 соединение", "2 соединения", "8 соединений",
    "11 соединений", "12 соединений", "21 соединение", "24 соединения",
  ]);
});
