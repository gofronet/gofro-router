import assert from "node:assert/strict";
import { serverSearch, serverState } from "./servers";

declare function test(name: string, run: () => void): void;

const server = { name: "Дом", public_key: "example", endpoint: "vpn.example.org:443", managed: false };
const router = { active_server_key: server.public_key, vpn_enabled: true };

test("server search includes the TLS endpoint and protocol", () => {
  assert.equal(serverSearch(server), "Дом vpn.example.org:443 Gofro Core");
});

test("server status distinguishes stale data, disabled VPN, loss of contact and other servers", () => {
  assert.equal(serverState(router, server, true, true).key, "unknown");
  assert.equal(serverState(router, server, false, true).key, "connected");
  assert.equal(serverState(router, server, false, false).key, "warning");
  assert.equal(serverState({ ...router, vpn_enabled: false }, server, false, false).key, "selected");
  assert.equal(serverState({ ...router, active_server_key: "another" }, server, false, true).key, "offline");
});
