import assert from "node:assert/strict";
import { nextSort, pageOf, tableRows, type Column } from "./data-table";

declare function test(name: string, run: () => void): void;

const clients = [
  { name: "Телефон 10", ip: "192.168.10.110", direct: true },
  { name: "TV", ip: "192.168.10.12", direct: false },
  { name: "Телефон 2", ip: "192.168.10.3", direct: true },
];
type Client = typeof clients[number];
const search = (row: Client) => `${row.name} ${row.ip}`;
const columns: Column<Client>[] = [
  { label: "Имя", value: row => row.name },
  { label: "IP", value: row => row.ip },
  { label: "Напрямую", value: row => Number(row.direct) },
];

test("search precedes numeric sorting, without changing the order used by the router", () => {
  const rows = tableRows(clients, columns, search, " ТЕЛЕФОН ", nextSort(null, 0));
  assert.deepEqual(rows.map(row => row.name), ["Телефон 2", "Телефон 10"]);
  const byIP = tableRows(clients, columns, search, "", nextSort(null, 1));
  assert.deepEqual(byIP, [clients[2], clients[1], clients[0]]);
  assert.equal(clients[0].name, "Телефон 10");
});

test("the third header click restores router order; equal statuses retain that order", () => {
  const asc = nextSort(null, 2);
  const desc = nextSort(asc, 2);
  assert.deepEqual(tableRows(clients, columns, search, "", desc), [clients[0], clients[2], clients[1]]);
  assert.equal(nextSort(desc, 2), null);
  assert.deepEqual(nextSort(desc, 0), { column: 0, direction: "ascending" });
});

test("pagination stays in bounds after an exclusion is removed", () => {
  assert.deepEqual(pageOf(clients, 2, 2).items, [clients[2]]);
  assert.equal(pageOf(clients.slice(0, 2), 2, 2).page, 1);
  assert.deepEqual(pageOf([], 3, 10), { page: 1, pages: 1, start: 0, items: [] });
});
