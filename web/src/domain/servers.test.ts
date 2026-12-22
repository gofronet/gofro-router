import assert from "node:assert/strict";
import { serverSearch, serverState, supported } from "./servers";

declare function test(name: string, run: () => void): void;

const server = { name: "Дом", public_key: "example", endpoint: "vpn.example.org:443", managed: false };
const router = { core_only: false, active_server_key: server.public_key, vpn_enabled: true };

test("legacy profiles remain searchable on a Core-only router but cannot be selected", () => {
  const coreOnly = { ...router, core_only: true };
  assert.equal(supported(coreOnly, server), false);
  assert.equal(supported(coreOnly, { ...server, core: true }), true);
  assert.equal(serverState(coreOnly, server, false, false).key, "unsupported");
  assert.match(serverSearch(server), /Дом vpn\.example\.org:443 WireGuard/);
});

test("server status distinguishes stale data, disabled VPN, loss of contact and other servers", () => {
  assert.equal(serverState(router, server, true, true).key, "unknown");
  assert.equal(serverState(router, server, false, true).key, "connected");
  assert.equal(serverState(router, server, false, false).key, "warning");
  assert.equal(serverState({ ...router, vpn_enabled: false }, server, false, false).key, "selected");
  assert.equal(serverState({ ...router, active_server_key: "another" }, server, false, true).key, "offline");
});
